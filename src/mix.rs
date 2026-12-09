//! Beat-matched DJ transitions between two mpv decks.
//!
//! The analysis and planning here are inspired by the documented behaviour of
//! BitChord's Automix, but the implementation is independent. AutoMix itself is
//! AGPL-3.0, so none of its code is copied here.

use crate::scraper::ytmusic::{WatchTracking, YTMusic};
use crate::stem::StemTransition;
use crate::vocal::{self, VOCAL_ACTIVE_THRESHOLD, VocalCurve};
use serde::{Deserialize, Serialize};
use std::os::unix::process::CommandExt;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use stratum_dsp::{AnalysisConfig, analyze_audio};

const ANALYSIS_VERSION: u32 = 4;
/// Stratum DSP is tuned at 44.1 kHz, so decode at the native rate rather than
/// downsampling and losing tempo accuracy.
const ANALYSIS_SAMPLE_RATE: u32 = 44_100;
const ANALYSIS_TIMEOUT: Duration = Duration::from_secs(180);
const MIN_BPM: f32 = 40.0;
const MIN_GRID_STABILITY: f32 = 0.30;
/// Largest deck-speed change we will apply to an incoming track. Beyond the
/// conventional ±8% DJ-fader range, keep both tracks at native speed and use a
/// filter handoff instead of forcing an audible time stretch.
const MAX_TEMPO_RATIO: f64 = 1.08;
const MIN_TEMPO_RATIO: f64 = 0.92;
const PRELOAD_LEAD_SECONDS: f64 = 2.5;

/// Resolution of the loudness curve kept alongside the beat grid. Half a
/// second is fine enough to find a drop or an outro without bloating the cache.
const ENERGY_HOP_SECONDS: f64 = 0.5;
/// A frame counts as audible when it reaches this fraction of the track's
/// own loud-end reference.
const AUDIBLE_ENERGY_FRACTION: f32 = 0.08;
/// The arrangement shift applied when the outgoing side ends at content end:
/// two bars of outgoing material moved under the blend, so the incoming
/// arrangement lands inside it rather than becoming the finish line.
const ARRANGEMENT_OVERLAP_BEATS: u32 = 8;
/// Never skip more than this much audible outgoing music to reach an earlier
/// energy cliff.
const MAX_DISCARDED_MUSIC_SECONDS: f64 = 12.0;
/// Where the low end changes hands inside a beat-matched blend.
const BASS_SWAP_FRACTION: f64 = 0.70;
const BEATS_PER_BAR: f64 = 4.0;

/// Phase-lock tuning. The lock is pulsed rather than continuous: a speed
/// change is only heard once audio already buffered has played out, so a
/// controller that reacted to every reading would keep correcting an error it
/// had already fixed.
const PHASE_LOCK_SAMPLES: usize = 5;
const PHASE_LOCK_DEADBAND_SECONDS: f64 = 0.008;
const PHASE_LOCK_SETTLE: Duration = Duration::from_millis(400);
const PHASE_LOCK_IN_PHASE: Duration = Duration::from_millis(500);
const PHASE_NUDGE: f64 = 0.03;
const PHASE_MAX_NUDGE: Duration = Duration::from_millis(1_500);
/// Once the outgoing track is this far into its exit its beat stops mattering.
const PHASE_LOCK_UNTIL: f64 = 0.90;
/// An offset larger than this fraction of a beat is a grid disagreement, not a
/// phase error, so it is left alone rather than chased.
const PHASE_LOCK_MAX_BEATS: f64 = 0.3;
/// Below this overlap there is no time to measure a phase error, nudge the
/// deck, and let it settle before the handoff. A jog pulse there only makes the
/// handover wobble, so short blends keep their plain tempo match.
const PHASE_LOCK_MIN_BLEND_SECONDS: f64 = 4.0;
/// A nudge never takes the incoming deck past this speed, even stacked on a
/// large tempo stretch.
const MAX_TOTAL_SPEED_UP: f64 = 1.12;

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackAnalysis {
    pub version: u32,
    pub bpm: f32,
    pub bpm_confidence: f32,
    pub grid_stability: f32,
    pub key_name: Option<String>,
    pub key_camelot: Option<String>,
    pub duration: f64,
    pub beats: Vec<f32>,
    pub downbeats: Vec<f32>,
    pub bars: Vec<f32>,
    /// Per-frame vocal presence in `0..=1`, sampled every `vocal_hop_seconds`.
    /// Empty when the vocal model was unavailable.
    #[serde(default)]
    pub vocal_activity: Vec<f32>,
    #[serde(default)]
    pub vocal_hop_seconds: f64,
    /// Full-band RMS every `energy_hop_seconds`, used to find drops, energy
    /// cliffs and the real end of the music.
    #[serde(default)]
    pub energy_curve: Vec<f32>,
    /// Low-band RMS (below ~200 Hz) every `energy_hop_seconds`.
    #[serde(default)]
    pub bass_energy_curve: Vec<f32>,
    #[serde(default)]
    pub energy_hop_seconds: f64,
}

impl TrackAnalysis {
    pub fn usable(&self) -> bool {
        // `bpm_confidence` is uncalibrated and often low even for correct tempos,
        // so the beat grid's own stability is the meaningful signal here.
        self.bpm >= MIN_BPM && self.grid_stability >= MIN_GRID_STABILITY && self.beats.len() >= 8
    }

    /// Seconds per bar, assuming 4/4.
    pub fn bar_seconds(&self) -> f64 {
        if self.bpm < MIN_BPM {
            return 2.0;
        }
        240.0 / f64::from(self.bpm)
    }

    /// First musically useful downbeat, falling back to the first beat and then zero.
    pub fn first_downbeat(&self) -> f64 {
        self.downbeats
            .first()
            .or_else(|| self.beats.first())
            .map_or(0.0, |time| f64::from(*time).max(0.0))
    }

    pub fn downbeat_near(&self, target: f64, tolerance: f64) -> Option<f64> {
        nearest(&self.downbeats, target, tolerance)
    }

    /// Latest downbeat at or before `limit`, within `window` seconds of it.
    pub fn downbeat_before(&self, limit: f64, window: f64) -> Option<f64> {
        latest(&self.downbeats, limit, window)
    }

    /// Latest beat at or before `limit`, within `window` seconds of it.
    pub fn beat_before(&self, limit: f64, window: f64) -> Option<f64> {
        latest(&self.beats, limit, window)
    }

    pub fn key_label(&self) -> Option<String> {
        match (&self.key_camelot, &self.key_name) {
            (Some(camelot), Some(name)) => Some(format!("{camelot} · {name}")),
            (Some(camelot), None) => Some(camelot.clone()),
            (None, Some(name)) => Some(name.clone()),
            (None, None) => None,
        }
    }

    /// Vocal presence near `time` on this track's own timeline.
    pub fn vocal_at(&self, time: f64) -> Option<f32> {
        let hop = self.vocal_hop_seconds;
        if self.vocal_activity.is_empty() || !hop.is_finite() || hop <= 0.0 || !time.is_finite() {
            return None;
        }
        if time <= 0.0 {
            return self.vocal_activity.first().copied();
        }
        let position = time / hop;
        let index = position.floor() as usize;
        if index >= self.vocal_activity.len() {
            return self.vocal_activity.last().copied();
        }
        let next = (index + 1).min(self.vocal_activity.len() - 1);
        let fraction = (position - index as f64) as f32;
        Some(self.vocal_activity[index] * (1.0 - fraction) + self.vocal_activity[next] * fraction)
    }

    /// A curve value at `time`, linearly interpolated, or `None` without a curve.
    fn curve_at(curve: &[f32], hop: f64, time: f64) -> Option<f32> {
        if curve.is_empty() || !hop.is_finite() || hop <= 0.0 || !time.is_finite() {
            return None;
        }
        if time <= 0.0 {
            return curve.first().copied();
        }
        let position = time / hop;
        let index = position.floor() as usize;
        if index >= curve.len() {
            return curve.last().copied();
        }
        let next = (index + 1).min(curve.len() - 1);
        let fraction = (position - index as f64) as f32;
        Some(curve[index] * (1.0 - fraction) + curve[next] * fraction)
    }

    pub fn energy_at(&self, time: f64) -> Option<f32> {
        Self::curve_at(&self.energy_curve, self.energy_hop_seconds, time)
    }

    fn energy_reference(&self) -> Option<f32> {
        let mut values = self
            .energy_curve
            .iter()
            .copied()
            .filter(|value| value.is_finite() && *value > 0.0)
            .collect::<Vec<_>>();
        if values.is_empty() {
            return None;
        }
        values.sort_by(f32::total_cmp);
        Some(values[((values.len() - 1) as f64 * 0.85).round() as usize])
    }

    fn mean_energy(&self, start: f64, end: f64) -> Option<f32> {
        let hop = self.energy_hop_seconds;
        if self.energy_curve.is_empty() || !hop.is_finite() || hop <= 0.0 || end <= start {
            return None;
        }
        let first = (start.max(0.0) / hop).ceil() as usize;
        let last = ((end / hop).floor() as usize).min(self.energy_curve.len().saturating_sub(1));
        if first > last {
            return None;
        }
        let mut total = 0.0_f64;
        let mut count = 0_usize;
        for value in self
            .energy_curve
            .iter()
            .take(last + 1)
            .skip(first)
            .filter(|value| value.is_finite())
        {
            total += f64::from(*value);
            count += 1;
        }
        (count > 0).then(|| (total / count as f64) as f32)
    }

    fn track_duration(&self) -> f64 {
        let from_curve = self.energy_curve.len() as f64 * self.energy_hop_seconds.max(0.0);
        self.duration.max(from_curve).max(1.0)
    }

    /// Where the track first makes sound.
    pub fn audible_start(&self) -> f64 {
        let Some(reference) = self.energy_reference() else {
            return self.first_downbeat();
        };
        let threshold = reference * 0.10;
        self.energy_curve
            .iter()
            .position(|value| value.is_finite() && *value >= threshold)
            .map_or_else(
                || self.first_downbeat(),
                |index| index as f64 * self.energy_hop_seconds,
            )
    }

    /// The end of the audible music, ignoring a trailing fade or silence.
    pub fn content_end(&self) -> f64 {
        let duration = self.track_duration();
        let Some(reference) = self.energy_reference() else {
            return duration;
        };
        let threshold = reference * AUDIBLE_ENERGY_FRACTION;
        let end = self
            .energy_curve
            .iter()
            .rposition(|value| value.is_finite() && *value >= threshold)
            .map(|index| (index + 1) as f64 * self.energy_hop_seconds)
            .map_or(duration, |time| time.min(duration));
        // A curve that reports almost the whole track as silent is wrong, not a
        // short song; trust the media duration instead.
        if end < duration * 0.5 { duration } else { end }
    }

    /// Where the incoming arrangement lands: the first sustained rise out of an
    /// intro. Falls back to the first downbeat when the curve cannot say.
    pub fn mix_in_drop(&self, latest: f64) -> f64 {
        let duration = self.track_duration();
        let latest = if latest.is_finite() && latest > 0.0 {
            latest.min(duration)
        } else {
            duration * 0.25
        };
        let fallback = self.first_downbeat().max(self.audible_start()).min(latest);
        let Some(reference) = self.energy_reference() else {
            return fallback;
        };
        let bar = self.bar_seconds();
        let audible = self.audible_start();
        for downbeat in &self.downbeats {
            let time = f64::from(*downbeat);
            if time < audible || time > latest {
                continue;
            }
            let before = self.mean_energy((time - bar).max(0.0), time);
            let after = self.mean_energy(time, (time + bar).min(duration));
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            if before <= 1e-5 {
                continue;
            }
            let rise = after / before;
            // The mean alone can see a rise a bar early because the window
            // reaches into it; demand that the beat itself is already loud.
            let immediate = self.energy_at(time + 0.25).unwrap_or(0.0);
            if rise >= 1.45 && after >= reference * 0.35 && immediate >= before * 1.20 {
                return time;
            }
        }
        fallback
    }

    /// Where the outgoing track should stop: an energy cliff near the end when
    /// one exists, otherwise the end of the music. The flag says whether the
    /// caller should apply the two-bar arrangement shift.
    pub fn mix_out_anchor(&self, content_end: f64) -> (f64, bool) {
        let duration = self.track_duration();
        let end = content_end.clamp(1.0, duration);
        let Some(reference) = self.energy_reference() else {
            return (end, true);
        };
        let bar = self.bar_seconds();
        let scan_start = (end - 35.0).max(duration * 0.70).max(0.0);
        for downbeat in &self.downbeats {
            let time = f64::from(*downbeat);
            if time < scan_start || time > end - 2.0 * bar {
                continue;
            }
            // An energy cliff is a sustained drop, not one quiet bar.
            let before = self.mean_energy((time - 2.0 * bar).max(0.0), time);
            let after = self.mean_energy(time, (time + 2.0 * bar).min(duration));
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            // The mean can still look like a drop a bar late because the window
            // reaches back into the loud section; demand the beat after the
            // candidate is already quiet, then take the earliest such beat.
            let immediate = self.energy_at(time + 0.25).unwrap_or(f32::MAX);
            if before >= reference * 0.35
                && after <= before * 0.55
                && immediate <= before * 0.70
                && end - time <= MAX_DISCARDED_MUSIC_SECONDS
            {
                return (time, false);
            }
        }
        (end, true)
    }
}

fn nearest(times: &[f32], target: f64, tolerance: f64) -> Option<f64> {
    times
        .iter()
        .map(|time| f64::from(*time))
        .filter(|time| *time >= 0.0 && (*time - target).abs() <= tolerance)
        .min_by(|left, right| (left - target).abs().total_cmp(&(right - target).abs()))
}

fn latest(times: &[f32], limit: f64, window: f64) -> Option<f64> {
    times
        .iter()
        .map(|time| f64::from(*time))
        .filter(|time| *time >= 0.0 && *time <= limit && *time >= limit - window)
        .max_by(|left, right| left.total_cmp(right))
}

#[derive(Clone, Debug)]
pub struct PreparedStream {
    pub url: String,
    pub tracking: Option<WatchTracking>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct PreparedTrack {
    pub video_id: String,
    pub analysis: Arc<TrackAnalysis>,
    pub stream: PreparedStream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixKind {
    Beatmatched,
    /// A musically shaped handoff for usable grids whose tempi should not be
    /// stretched onto one another.
    DjFilter,
    Crossfade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TempoMatchMode {
    Normal,
    /// The incoming analysis is roughly twice the outgoing tempo, so every
    /// second incoming beat is aligned to the outgoing grid.
    HalfTime,
    /// The incoming analysis is roughly half the outgoing tempo, so its beats
    /// are treated as the slower half of the outgoing grid.
    DoubleTime,
}

impl TempoMatchMode {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::HalfTime => Some("half-time"),
            Self::DoubleTime => Some("double-time"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TempoMatch {
    ratio: f64,
    mode: TempoMatchMode,
}

#[derive(Clone, Debug)]
pub struct MixPlan {
    pub outgoing_video_id: String,
    pub incoming_video_id: String,
    pub outgoing_bpm: f32,
    pub incoming_bpm: f32,
    pub tempo_ratio: f64,
    pub tempo_match_mode: TempoMatchMode,
    /// Seconds into the outgoing track where the blend begins.
    pub mix_start: f64,
    /// Seconds into the incoming track where it starts.
    pub incoming_cue: f64,
    pub blend_duration: f64,
    pub bars: u32,
    pub kind: MixKind,
    /// Fraction of the overlap in which both tracks are estimated to be singing.
    pub vocal_overlap: f64,
    /// Where the low end changes hands, as a fraction of the overlap.
    pub bass_swap_fraction: f64,
    /// Beats in the overlap (0 for a fallback crossfade).
    pub overlap_beats: u32,
}

impl MixPlan {
    pub fn incoming_bpm_after_match(&self) -> f32 {
        (f64::from(self.incoming_bpm) * self.tempo_ratio) as f32
    }

    pub fn tempo_label(&self) -> String {
        if let Some(mode) = self.tempo_match_mode.label() {
            format!(
                "{:.0}↔{:.0} BPM · {mode}",
                self.outgoing_bpm, self.incoming_bpm
            )
        } else {
            format!(
                "{:.0}→{:.0} BPM",
                self.outgoing_bpm,
                self.incoming_bpm_after_match()
            )
        }
    }

    pub fn preload_at(&self) -> f64 {
        (self.mix_start - PRELOAD_LEAD_SECONDS).max(0.0)
    }

    /// How far into the overlap playback already is when the transition is
    /// actually started.
    ///
    /// The UI notices `mix_start` on its next tick, and a seek can land inside
    /// the blend, so both decks must begin here instead of replaying the top of
    /// the clip. Clamped to the overlap so a late start cannot run past it.
    pub fn start_offset(&self, position: f64) -> f64 {
        (position - self.mix_start).clamp(0.0, self.blend_duration)
    }

    /// Where the incoming deck belongs after `offset` seconds of the blend.
    /// The outgoing deck runs at native speed, the incoming at `tempo_ratio`.
    pub fn incoming_position_at(&self, offset: f64) -> f64 {
        self.incoming_cue + offset * self.tempo_ratio
    }

    /// True once playback is past the whole overlap, so starting a transition
    /// now would only replay audio the listener has already moved past.
    pub fn blend_finished(&self, position: f64) -> bool {
        position >= self.mix_start + self.blend_duration
    }
}

/// Builds a transition plan. Returns `None` when the tracks are too short to overlap.
pub fn plan_transition(
    outgoing_video_id: &str,
    outgoing: &TrackAnalysis,
    outgoing_duration: f64,
    incoming_video_id: &str,
    incoming: &TrackAnalysis,
    blend_bars: u32,
    fallback_seconds: f64,
) -> Option<MixPlan> {
    let duration = if outgoing_duration > 1.0 {
        outgoing_duration
    } else {
        outgoing.duration
    };
    if duration < 20.0 {
        return None;
    }
    let content_end = outgoing.content_end().min(duration);

    let fallback = || {
        let incoming_cue = incoming.audible_start().max(0.0);
        let incoming_room = if incoming.duration > 1.0 {
            (incoming.duration - 5.0 - incoming_cue).max(0.0)
        } else {
            f64::INFINITY
        };
        let blend = fallback_seconds
            .clamp(2.0, 30.0)
            .min((content_end / 2.0).max(2.0))
            .min(incoming_room);
        if blend < 0.5 {
            return None;
        }
        Some(with_vocal_overlap(
            MixPlan {
                outgoing_video_id: outgoing_video_id.to_owned(),
                incoming_video_id: incoming_video_id.to_owned(),
                outgoing_bpm: outgoing.bpm,
                incoming_bpm: incoming.bpm,
                tempo_ratio: 1.0,
                tempo_match_mode: TempoMatchMode::Normal,
                mix_start: (content_end - blend).max(0.0),
                incoming_cue,
                blend_duration: blend,
                bars: 0,
                kind: MixKind::Crossfade,
                vocal_overlap: 0.0,
                bass_swap_fraction: 0.5,
                overlap_beats: 0,
            },
            outgoing,
            incoming,
        ))
    };

    if !outgoing.usable() || !incoming.usable() {
        return fallback();
    }

    let Some(tempo_match) = choose_tempo_match(outgoing, incoming) else {
        // A pair with trustworthy grids but an uncomfortably large stretch is
        // still richer than an unanalysed pair. Keep both decks at their native
        // speed and hide the unmatched kicks behind a short filter handoff.
        let (anchor, _) = outgoing.mix_out_anchor(content_end);
        let out_beat = 60.0 / f64::from(outgoing.bpm);
        let target_end = anchor.min(duration);
        let mix_end = outgoing
            .downbeat_before(target_end, 4.0 * out_beat)
            .unwrap_or(target_end);
        let requested = fallback_seconds.clamp(4.0, 8.0);
        let start_target = (mix_end - requested).max(0.0);
        let mix_start = outgoing
            .downbeat_before(start_target, 2.0 * out_beat)
            .unwrap_or(start_target);
        let blend_duration = mix_end - mix_start;
        let incoming_cue = incoming.audible_start().max(0.0);
        let incoming_room = incoming.duration - 5.0 - incoming_cue;
        if mix_start <= 0.0 || blend_duration < 2.0 || incoming_room < blend_duration {
            return fallback();
        }
        let overlap_beats = (blend_duration / out_beat).round().max(1.0) as u32;
        return Some(with_vocal_overlap(
            MixPlan {
                outgoing_video_id: outgoing_video_id.to_owned(),
                incoming_video_id: incoming_video_id.to_owned(),
                outgoing_bpm: outgoing.bpm,
                incoming_bpm: incoming.bpm,
                tempo_ratio: 1.0,
                tempo_match_mode: TempoMatchMode::Normal,
                mix_start,
                incoming_cue,
                blend_duration,
                bars: overlap_beats / 4,
                kind: MixKind::DjFilter,
                vocal_overlap: 0.0,
                bass_swap_fraction: 0.5,
                overlap_beats,
            },
            outgoing,
            incoming,
        ));
    };

    let mut bars = blend_bars.clamp(1, 32);
    if outgoing.grid_stability < 0.45 || incoming.grid_stability < 0.45 {
        bars = bars.min(4);
    }
    let mut overlap_beats = bars * 4;
    let out_beat = 60.0 / f64::from(outgoing.bpm);
    let in_beat = 60.0 / f64::from(incoming.bpm);

    // End on the outgoing arrangement rather than the file end. When no energy
    // cliff is found, move both decks two bars earlier so the incoming drop
    // lands inside the overlap instead of exactly on the last beat.
    let (anchor, is_content_end) = outgoing.mix_out_anchor(content_end);
    let shift = if is_content_end {
        f64::from(ARRANGEMENT_OVERLAP_BEATS) * out_beat
    } else {
        0.0
    };
    let end_target = (anchor - shift).max(1.0);

    // The incoming track is cued so its mix-in/drop lands two bars before the
    // overlap ends — around where the low end changes hands — rather than on
    // the last beat, when there is nothing left for the arrangement to arrive
    // into.
    let audible = incoming.audible_start().max(0.0);
    let latest_cue = (incoming.duration * 0.25).max(incoming.first_downbeat());
    let drop = incoming.mix_in_drop(latest_cue).max(audible);
    // A blend cannot be longer than the incoming material before its drop, or
    // the cue would have to start before the track does.
    let before_drop = (((drop - audible) / in_beat).max(0.0) as u32 / 4) * 4;
    if before_drop >= 4 && before_drop < overlap_beats {
        overlap_beats = before_drop;
    }
    if overlap_beats < 4 {
        return fallback();
    }
    let lead_beats = overlap_beats.saturating_sub(ARRANGEMENT_OVERLAP_BEATS);
    let mut incoming_cue = (drop - f64::from(lead_beats) * in_beat)
        .max(audible)
        .min(drop);

    // Do not run the incoming deck out of material during the blend. Shrinking
    // the overlap moves the cue later, so this converges in one step.
    if incoming.duration > 1.0 {
        let needed = f64::from(overlap_beats) * in_beat;
        let remaining = incoming.duration - 5.0 - incoming_cue;
        if remaining < needed {
            let usable_bar_beats = ((remaining.max(0.0) / in_beat) as u32 / 4) * 4;
            if usable_bar_beats < 4 {
                return fallback();
            }
            overlap_beats = usable_bar_beats;
            let lead_beats = overlap_beats.saturating_sub(ARRANGEMENT_OVERLAP_BEATS);
            incoming_cue = (drop - f64::from(lead_beats) * in_beat)
                .max(audible)
                .min(drop);
        }
    }

    let blend_duration = f64::from(overlap_beats) * out_beat;
    if blend_duration > duration * 0.6 {
        return fallback();
    }
    let start_target = end_target - blend_duration;
    if start_target <= 5.0 {
        return fallback();
    }
    let tolerance = out_beat * 2.0;
    let mix_start = outgoing
        .downbeat_before(start_target, tolerance)
        .or_else(|| outgoing.downbeat_near(start_target, tolerance))
        .or_else(|| outgoing.beat_before(start_target, out_beat * 0.5))
        .unwrap_or(start_target);
    if mix_start <= 0.0 || mix_start + blend_duration > duration + 0.001 {
        return fallback();
    }

    let bars = overlap_beats / 4;
    let bass_swap_prior = if overlap_beats >= 8 {
        let swap_beats =
            (BASS_SWAP_FRACTION * f64::from(overlap_beats) / BEATS_PER_BAR).round() * BEATS_PER_BAR;
        (swap_beats / f64::from(overlap_beats)).clamp(0.55, 0.90)
    } else {
        BASS_SWAP_FRACTION
    };
    let bass_swap_fraction = bass_swap_fraction_for(
        outgoing,
        incoming,
        BassSwapWindow {
            mix_start,
            incoming_cue,
            out_beat,
            in_beat,
            overlap_beats,
        },
        bass_swap_prior,
    );

    Some(with_vocal_overlap(
        MixPlan {
            outgoing_video_id: outgoing_video_id.to_owned(),
            incoming_video_id: incoming_video_id.to_owned(),
            outgoing_bpm: outgoing.bpm,
            incoming_bpm: incoming.bpm,
            tempo_ratio: tempo_match.ratio,
            tempo_match_mode: tempo_match.mode,
            mix_start,
            incoming_cue,
            blend_duration,
            bars,
            kind: MixKind::Beatmatched,
            vocal_overlap: 0.0,
            bass_swap_fraction,
            overlap_beats,
        },
        outgoing,
        incoming,
    ))
}

/// Fills in how much of a plan's overlap has both tracks singing.
fn with_vocal_overlap(
    mut plan: MixPlan,
    outgoing: &TrackAnalysis,
    incoming: &TrackAnalysis,
) -> MixPlan {
    plan.vocal_overlap = vocal_overlap(
        outgoing,
        incoming,
        plan.mix_start,
        plan.mix_start + plan.blend_duration,
        plan.incoming_cue,
        plan.tempo_ratio,
    )
    .unwrap_or(0.0);
    plan
}

/// Fraction of the outgoing window where both tracks are vocally active.
///
/// The incoming curve is sampled at `incoming_cue + (time - mix_start) * rate`,
/// which is where the incoming deck actually is while the outgoing timeline
/// plays at its normal speed. Returns `None` when either track has no mask.
pub fn vocal_overlap(
    outgoing: &TrackAnalysis,
    incoming: &TrackAnalysis,
    out_start: f64,
    out_end: f64,
    in_start: f64,
    rate: f64,
) -> Option<f64> {
    let out_hop = outgoing.vocal_hop_seconds;
    let in_hop = incoming.vocal_hop_seconds;
    if outgoing.vocal_activity.is_empty()
        || incoming.vocal_activity.is_empty()
        || !out_hop.is_finite()
        || out_hop <= 0.0
        || !in_hop.is_finite()
        || in_hop <= 0.0
        || !out_end.is_finite()
        || out_end <= out_start
    {
        return None;
    }
    let rate = if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    };
    let first = (out_start.max(0.0) / out_hop).ceil() as usize;
    let last =
        ((out_end / out_hop).floor() as usize).min(outgoing.vocal_activity.len().saturating_sub(1));
    if first > last {
        return None;
    }
    let mut both = 0_usize;
    let mut total = 0_usize;
    for (index, activity) in outgoing
        .vocal_activity
        .iter()
        .enumerate()
        .take(last + 1)
        .skip(first)
    {
        total += 1;
        if *activity < VOCAL_ACTIVE_THRESHOLD {
            continue;
        }
        let time = index as f64 * out_hop;
        let target = in_start + (time - out_start) * rate;
        if incoming
            .vocal_at(target)
            .is_some_and(|value| value >= VOCAL_ACTIVE_THRESHOLD)
        {
            both += 1;
        }
    }
    (total > 0).then(|| both as f64 / total as f64)
}

/// Picks the least disruptive of normal, double-time and half-time matching.
fn choose_tempo_match(outgoing: &TrackAnalysis, incoming: &TrackAnalysis) -> Option<TempoMatch> {
    let outgoing_bpm = f64::from(outgoing.bpm);
    let incoming_bpm = f64::from(incoming.bpm);
    if outgoing_bpm < f64::from(MIN_BPM) || incoming_bpm < f64::from(MIN_BPM) {
        return None;
    }
    let base = outgoing_bpm / incoming_bpm;
    [
        TempoMatch {
            ratio: base,
            mode: TempoMatchMode::Normal,
        },
        TempoMatch {
            ratio: base * 2.0,
            mode: TempoMatchMode::HalfTime,
        },
        TempoMatch {
            ratio: base / 2.0,
            mode: TempoMatchMode::DoubleTime,
        },
    ]
    .into_iter()
    .filter(|candidate| (0.5..=2.0).contains(&candidate.ratio))
    .min_by(|left, right| left.ratio.ln().abs().total_cmp(&right.ratio.ln().abs()))
    .filter(|candidate| {
        (MIN_TEMPO_RATIO..=MAX_TEMPO_RATIO).contains(&candidate.ratio)
            && (candidate.mode == TempoMatchMode::Normal
                || supports_half_double_time(outgoing, incoming))
    })
}

/// Half/double-time arithmetic is only trustworthy when both analyses contain
/// stable bar structure. Otherwise unrelated tempi can look compatible merely
/// because one reported number is close to twice the other.
fn supports_half_double_time(outgoing: &TrackAnalysis, incoming: &TrackAnalysis) -> bool {
    outgoing.grid_stability >= 0.55
        && incoming.grid_stability >= 0.55
        && downbeats_form_bars(outgoing)
        && downbeats_form_bars(incoming)
}

fn downbeats_form_bars(analysis: &TrackAnalysis) -> bool {
    if analysis.downbeats.len() < 6 || analysis.bpm < MIN_BPM {
        return false;
    }
    let expected = analysis.bar_seconds();
    let spans = analysis
        .downbeats
        .windows(2)
        .map(|pair| f64::from(pair[1] - pair[0]))
        .filter(|span| span.is_finite() && *span > 0.0)
        .collect::<Vec<_>>();
    if spans.len() < 5 {
        return false;
    }
    let agreeing = spans
        .iter()
        .filter(|span| (**span - expected).abs() <= expected * 0.15)
        .count();
    agreeing * 4 >= spans.len() * 3
}

/// Where `time` falls inside its own local beat: seconds since the last beat
/// and that beat's length.
///
/// The downbeats the analyzer found bound the bar, so a track whose tempo
/// drifts still reads its local beat instead of one counted off the first beat
/// minutes ago. Falls back to the nominal tempo when the grid cannot help.
fn beat_phase(analysis: &TrackAnalysis, time: f64) -> Option<(f64, f64)> {
    if !time.is_finite() {
        return None;
    }
    let from_tempo = if analysis.bpm > 0.0 {
        60.0 / f64::from(analysis.bpm)
    } else {
        0.0
    };
    let mut beat = from_tempo;
    let mut origin = if analysis.beats.is_empty() {
        0.0
    } else {
        f64::from(analysis.beats[0])
    };

    if !analysis.downbeats.is_empty() {
        let next = analysis
            .downbeats
            .partition_point(|value| f64::from(*value) <= time);
        if next >= 1 {
            let previous = f64::from(analysis.downbeats[next - 1]);
            origin = previous;
            if next < analysis.downbeats.len() && from_tempo > 0.0 {
                let span = f64::from(analysis.downbeats[next]) - previous;
                let beats = (span / from_tempo).round();
                // A bar of one to eight beats is a bar; anything longer is a
                // stretch with no downbeat and dividing it would invent a tempo.
                if span > 0.0 && (1.0..=8.0).contains(&beats) {
                    beat = span / beats;
                }
            }
        }
    }

    if beat <= 0.0 || !beat.is_finite() {
        return None;
    }
    Some(((time - origin).rem_euclid(beat), beat))
}

/// How far the incoming beat sits ahead of the outgoing one, in
/// incoming-timeline seconds.
///
/// `rate` is the incoming deck's tempo stretch relative to the outgoing one.
/// The two grids are compared in shared wall seconds and wrapped to the shorter
/// of the two beats, so a pair counted at half or double time still locks on the
/// pulse they share. Returns `None` when either track has no usable grid or the
/// offset is too large to be a phase error rather than a grid disagreement.
pub fn beat_phase_error(
    outgoing: &TrackAnalysis,
    out_time: f64,
    incoming: &TrackAnalysis,
    in_time: f64,
    rate: f64,
) -> Option<f64> {
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let (out_since, out_beat) = beat_phase(outgoing, out_time)?;
    let (in_since, in_beat) = beat_phase(incoming, in_time)?;
    let period = out_beat.min(in_beat / rate);
    if !period.is_finite() || period <= 0.0 {
        return None;
    }
    let mut diff = (in_since / rate - out_since).rem_euclid(period);
    if diff > period / 2.0 {
        diff -= period;
    }
    if diff.abs() > period * PHASE_LOCK_MAX_BEATS {
        return None;
    }
    Some(diff * rate)
}

fn curve_reference(curve: &[f32]) -> Option<f64> {
    let mut values = curve
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .collect::<Vec<_>>();
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let upper = f64::from(values[((values.len() - 1) as f64 * 0.9) as usize]);
    let peak = f64::from(*values.last().unwrap_or(&0.0));
    upper
        .max(peak * 0.25)
        .is_sign_positive()
        .then_some(upper.max(peak * 0.25))
}

fn curve_mean(curve: &[f32], hop: f64, start: f64, end: f64) -> Option<f64> {
    if curve.is_empty() || hop <= 0.0 || !hop.is_finite() || end <= start {
        return None;
    }
    let first = (start.max(0.0) / hop).ceil() as usize;
    let last = ((end / hop).floor() as usize).min(curve.len().saturating_sub(1));
    if first > last {
        return None;
    }
    let values = curve
        .iter()
        .take(last + 1)
        .skip(first)
        .copied()
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    (!values.is_empty())
        .then(|| values.iter().map(|value| f64::from(*value)).sum::<f64>() / values.len() as f64)
}

fn low_energy_change(analysis: &TrackAnalysis, at: f64, window: f64) -> Option<f64> {
    let reference = curve_reference(&analysis.bass_energy_curve)?;
    if reference <= 1e-9 {
        return None;
    }
    let before = curve_mean(
        &analysis.bass_energy_curve,
        analysis.energy_hop_seconds,
        at - window,
        at,
    )?;
    let after = curve_mean(
        &analysis.bass_energy_curve,
        analysis.energy_hop_seconds,
        at,
        at + window,
    )?;
    Some((after / reference).clamp(0.0, 1.5) - (before / reference).clamp(0.0, 1.5))
}

/// Chooses the shared-grid beat where the incoming low end rises while the
/// outgoing one falls. Weak or missing evidence leaves the musical prior in
/// charge; analysis never invents a move from a flat curve.
#[derive(Clone, Copy)]
struct BassSwapWindow {
    mix_start: f64,
    incoming_cue: f64,
    out_beat: f64,
    in_beat: f64,
    overlap_beats: u32,
}

fn bass_swap_fraction_for(
    outgoing: &TrackAnalysis,
    incoming: &TrackAnalysis,
    window: BassSwapWindow,
    prior: f64,
) -> f64 {
    let BassSwapWindow {
        mix_start,
        incoming_cue,
        out_beat,
        in_beat,
        overlap_beats,
    } = window;
    if overlap_beats < 4 {
        return prior;
    }
    let first = (f64::from(overlap_beats) * 0.5).ceil() as u32;
    let last = (f64::from(overlap_beats) * 0.85).floor() as u32;
    let mut best: Option<(u32, f64)> = None;
    for beat in first..=last.max(first) {
        let out_at = mix_start + f64::from(beat) * out_beat;
        let in_at = incoming_cue + f64::from(beat) * in_beat;
        let outgoing_change = low_energy_change(outgoing, out_at, out_beat);
        let incoming_change = low_energy_change(incoming, in_at, in_beat);
        if outgoing_change.is_none() && incoming_change.is_none() {
            continue;
        }
        let score = incoming_change.unwrap_or(0.0) - outgoing_change.unwrap_or(0.0);
        let replace = best.is_none_or(|(best_beat, best_score)| {
            score > best_score + 1e-6
                || ((score - best_score).abs() <= 1e-6
                    && (f64::from(beat) / f64::from(overlap_beats) - prior).abs()
                        < (f64::from(best_beat) / f64::from(overlap_beats) - prior).abs())
        });
        if replace {
            best = Some((beat, score));
        }
    }
    best.filter(|(_, score)| *score >= 0.25)
        .map_or(prior, |(beat, _)| {
            f64::from(beat) / f64::from(overlap_beats)
        })
}

/// The vocal-clash amount used for fader and filter shaping.
///
/// A separated outgoing clip has already dealt with the clash, so applying the
/// vocal-clash ride on top would flatten the fader curve and close the filters
/// a second time, leaving the blend thin and muffled.
pub fn shaping_clash(vocal_separation: bool, stem_active: bool, vocal_overlap: f64) -> f64 {
    if vocal_separation && !stem_active {
        vocal_overlap.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Equal-power gains for the outgoing and incoming decks at `progress` (0..=1).
pub fn equal_power_gains(progress: f64) -> (f64, f64) {
    let progress = progress.clamp(0.0, 1.0);
    let angle = progress * std::f64::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Linear ramp between two values.
pub fn ramp(from: f64, to: f64, progress: f64) -> f64 {
    from + (to - from) * progress.clamp(0.0, 1.0)
}

/// Geometric interpolation, because pitch is logarithmic.
fn glide(from: f64, to: f64, amount: f64) -> f64 {
    if from <= 0.0 || to <= 0.0 {
        return ramp(from, to, amount);
    }
    from * (to / from).powf(amount.clamp(0.0, 1.0))
}

/// DJ-style fader pair for a beat-matched blend.
///
/// The outgoing deck is held at full until the bass swap and pulled quickly
/// after it; the incoming deck is already fully up by the swap. Two full
/// faders sum past unity, so the pair is trimmed back to constant power. A
/// head-on vocal collision falls back toward a plain equal-power crossfade,
/// where two faders up would only make the collision louder.
pub fn blend_gains(progress: f64, clash: f64, swap: f64) -> (f64, f64) {
    let progress = progress.clamp(0.0, 1.0);
    let clash = clash.clamp(0.0, 1.0);
    let swap = swap.clamp(0.15, 0.95);
    let (plain_out, plain_in) = equal_power_gains(progress);

    let dj_in = ((progress / swap).clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).sin();
    let dj_out = if progress <= swap {
        1.0
    } else {
        (((progress - swap) / (1.0 - swap)).clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).cos()
    };

    let hold = 1.0 - clash;
    let incoming = plain_in + (dj_in - plain_in) * hold;
    let outgoing = plain_out + (dj_out - plain_out) * hold;
    let sum = incoming + outgoing;
    let trim = if sum > 1.0 { 1.0 / sum.sqrt() } else { 1.0 };
    (outgoing * trim, incoming * trim)
}

/// Faders for an unmatched-tempo filter handoff. The incoming deck rises a
/// little early behind its high-pass while the outgoing deck is held behind
/// the closing low-pass. Vocal collisions pull both curves back toward the
/// safer equal-power pair.
pub fn filter_transition_gains(progress: f64, clash: f64) -> (f64, f64) {
    let progress = progress.clamp(0.0, 1.0);
    let clash = clash.clamp(0.0, 1.0);
    let (plain_out, plain_in) = equal_power_gains(progress);
    let styled_in = (progress.powf(0.8) * std::f64::consts::FRAC_PI_2).sin();
    let styled_out = (progress.powf(1.6) * std::f64::consts::FRAC_PI_2).cos();
    let incoming = styled_in + (plain_in - styled_in) * clash;
    let outgoing = styled_out + (plain_out - styled_out) * clash;
    let sum = incoming + outgoing;
    let trim = if sum > 1.0 { 1.0 / sum.sqrt() } else { 1.0 };
    (outgoing * trim, incoming * trim)
}

/// Filters that make a beat-matched blend read as a handover rather than a
/// fade: the outgoing track loses its top as it leaves, and the incoming track
/// enters with its body lifted and opens out before it is alone.
///
/// Returns `(outgoing_low_pass_hz, incoming_high_pass_hz)`. A full vocal
/// collision moves both gestures earlier and further.
pub fn blend_filters(progress: f64, clash: f64) -> (Option<f64>, Option<f64>) {
    let progress = progress.clamp(0.0, 1.0);
    let clash = clash.clamp(0.0, 1.0);

    let entry = glide(520.0, 950.0, clash);
    let open_by = ramp(0.45, 0.70, clash);
    let remaining = (1.0 - progress / open_by).clamp(0.0, 1.0);
    let high_pass = glide(20.0, entry, remaining.powf(0.35));
    let high_pass = (high_pass > 40.0).then(|| high_pass.round());

    let exit_from = ramp(0.30, 0.12, clash);
    let amount = ((progress - exit_from) / (1.0 - exit_from)).clamp(0.0, 1.0);
    let floor = glide(2_200.0, 1_100.0, clash);
    let low_pass = glide(20_000.0, floor, amount);
    let low_pass = (low_pass < 19_500.0).then(|| low_pass.round());

    (low_pass, high_pass)
}

/// A stronger filter ride for tracks whose grids are trustworthy but whose
/// tempi should remain independent. It removes the outgoing body while the
/// incoming track opens, masking unmatched kicks without pretending they are
/// beat-matched.
pub fn filter_transition_filters(progress: f64, clash: f64) -> (Option<f64>, Option<f64>) {
    let progress = progress.clamp(0.0, 1.0);
    let clash = clash.clamp(0.0, 1.0);
    let floor = glide(300.0, 1_100.0, clash);
    // Start neutral and close smoothly. Jumping straight to 7 kHz at the first
    // transition tick was itself a one-time coefficient discontinuity.
    let outgoing = glide(20_000.0, floor, progress.powf(0.65));

    let entry = glide(900.0, 1_400.0, clash);
    let open_by = ramp(0.45, 0.65, clash);
    let remaining = (1.0 - progress / open_by).clamp(0.0, 1.0);
    let incoming = glide(20.0, entry, remaining.powf(0.4));
    (
        (outgoing < 19_500.0).then(|| outgoing.round()),
        (incoming > 40.0).then(|| incoming.round()),
    )
}

/// The low-end handover as the high-pass corner each deck carries.
///
/// Until the swap the incoming track is high-passed at the bass corner while
/// the outgoing track is open; afterwards the outgoing track is cut and the
/// incoming one opens. The move is half a beat wide and ends on the swap, so
/// only one kick is present at a time without a hole in the low end.
///
/// Returns `(outgoing_high_pass_hz, incoming_high_pass_hz)`.
pub fn bass_swap_high_pass(
    progress: f64,
    swap: f64,
    overlap_beats: u32,
    active: bool,
) -> (Option<f64>, Option<f64>) {
    if !active {
        return (None, None);
    }
    let beats = f64::from(overlap_beats.max(1));
    let width = (0.5 / beats).clamp(0.008, 0.08);
    let start = swap.clamp(0.05, 0.95) - width;
    let handover = ((progress - start) / width).clamp(0.0, 1.0);
    let outgoing = glide(20.0, 200.0, handover);
    let incoming = glide(200.0, 20.0, handover);
    (
        (outgoing > 40.0).then(|| outgoing.round()),
        (incoming > 40.0).then(|| incoming.round()),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixFilter {
    pub low_pass_hz: Option<f64>,
    pub high_pass_hz: Option<f64>,
}

impl MixFilter {
    pub const fn neutral() -> Self {
        Self {
            low_pass_hz: None,
            high_pass_hz: None,
        }
    }

    /// True when at least one corner has moved enough to be worth an IPC round
    /// trip. Sub-percent moves are inaudible and would otherwise flood mpv at
    /// the UI tick rate.
    pub fn differs_from(self, other: Self) -> bool {
        fn moved(left: Option<f64>, right: Option<f64>) -> bool {
            match (left, right) {
                (None, None) => false,
                (Some(left), Some(right)) => {
                    let scale = left.abs().max(right.abs()).max(1.0);
                    (left - right).abs() >= (scale * 0.005).max(1.0)
                }
                _ => true,
            }
        }
        moved(self.low_pass_hz, other.low_pass_hz) || moved(self.high_pass_hz, other.high_pass_hz)
    }
}

#[derive(Clone, Debug)]
pub struct Transition {
    pub plan: MixPlan,
    pub incoming_loaded: bool,
    pub started_at: Option<Instant>,
    pub handoff_done: bool,
    pub incoming_position: f64,
    /// The outgoing audio is coming from a prepared stem clip instead of `player`.
    pub stem_active: bool,
    /// The stem clip has loaded and may be started at the mix start.
    pub stem_loaded: bool,
    /// Filter last sent to the active wall-clock deck (`self.player`).
    pub last_active_filter: Option<MixFilter>,
    /// Filter last sent to the retiring deck (`self.mix_player`).
    pub last_retiring_filter: Option<MixFilter>,
    /// When the transition was paused, so wall-clock progress can be frozen.
    paused_at: Option<Instant>,
    paused_total: Duration,
    /// End of the current one-shot speed pulse used to line the beats up.
    pub phase_pulse_until: Option<Instant>,
    /// Earliest time the next phase reading is trustworthy.
    pub next_phase_check: Option<Instant>,
    /// Phase errors gathered since the last nudge, in incoming-timeline seconds.
    phase_samples: Vec<f64>,
}

impl Transition {
    pub fn new(plan: MixPlan) -> Self {
        Self {
            incoming_position: plan.incoming_cue,
            plan,
            incoming_loaded: false,
            started_at: None,
            handoff_done: false,
            stem_active: false,
            stem_loaded: false,
            // Both decks are spawned with a neutral graph. Recording that here
            // keeps the first tick from resending it before the graph is ready.
            last_active_filter: Some(MixFilter::neutral()),
            last_retiring_filter: Some(MixFilter::neutral()),
            paused_at: None,
            paused_total: Duration::ZERO,
            phase_pulse_until: None,
            next_phase_check: None,
            phase_samples: Vec::new(),
        }
    }

    pub fn is_started(&self) -> bool {
        self.started_at.is_some()
    }

    /// Time spent in the transition, excluding paused intervals.
    pub fn elapsed(&self) -> Duration {
        let Some(started_at) = self.started_at else {
            return Duration::ZERO;
        };
        let now = self.paused_at.unwrap_or_else(Instant::now);
        now.saturating_duration_since(started_at)
            .saturating_sub(self.paused_total)
    }

    pub fn progress(&self) -> f64 {
        (self.elapsed().as_secs_f64() / self.plan.blend_duration).clamp(0.0, 1.0)
    }

    pub fn pause(&mut self) {
        if self.started_at.is_some() && self.paused_at.is_none() {
            self.paused_at = Some(Instant::now());
        }
    }

    pub fn resume(&mut self) {
        if let Some(paused_at) = self.paused_at.take() {
            self.paused_total += paused_at.elapsed();
        }
    }

    /// Holds the first phase reading until the two players have settled after
    /// the incoming deck starts.
    pub fn begin_phase_lock(&mut self, now: Instant) {
        self.next_phase_check = Some(now + PHASE_LOCK_SETTLE);
        self.phase_samples.clear();
    }

    /// Drops any pulse or reading in flight. The caller is responsible for
    /// putting the deck back on its plain tempo-matched speed.
    pub fn reset_phase_lock(&mut self) {
        self.phase_pulse_until = None;
        self.next_phase_check = None;
        self.phase_samples.clear();
    }

    /// The speed the incoming deck should run at right now to keep its beats on
    /// the outgoing track's, or `None` to leave it alone.
    ///
    /// The lock measures the offset a handful of times, takes the median so
    /// player position jitter cannot trigger a correction, and then runs the
    /// incoming deck a few percent fast or slow for exactly as long as the
    /// measured offset needs. When the pulse ends the deck returns to its
    /// tempo-matched speed and the lock waits for the players to settle before
    /// measuring again.
    pub fn phase_lock_speed(
        &mut self,
        outgoing: &TrackAnalysis,
        out_time: f64,
        incoming: &TrackAnalysis,
        in_time: f64,
        now: Instant,
    ) -> Option<f64> {
        if self.plan.kind != MixKind::Beatmatched || self.handoff_done {
            return None;
        }
        if self.plan.blend_duration < PHASE_LOCK_MIN_BLEND_SECONDS {
            return None;
        }
        let base = self.plan.tempo_ratio;

        if let Some(until) = self.phase_pulse_until {
            if now < until {
                return None;
            }
            self.phase_pulse_until = None;
            self.next_phase_check = Some(now + PHASE_LOCK_SETTLE);
            self.phase_samples.clear();
            return Some(base);
        }

        if self.progress() >= PHASE_LOCK_UNTIL {
            return None;
        }
        if self.next_phase_check.is_some_and(|at| now < at) {
            return None;
        }

        self.phase_samples.push(beat_phase_error(
            outgoing, out_time, incoming, in_time, base,
        )?);
        if self.phase_samples.len() < PHASE_LOCK_SAMPLES {
            return None;
        }

        // Positive means the incoming beat is ahead of the outgoing one.
        let mut samples = std::mem::take(&mut self.phase_samples);
        samples.sort_by(f64::total_cmp);
        let median = samples[samples.len() / 2];
        if median.abs() < PHASE_LOCK_DEADBAND_SECONDS {
            self.next_phase_check = Some(now + PHASE_LOCK_IN_PHASE);
            return None;
        }

        let factor = if median > 0.0 {
            1.0 - PHASE_NUDGE
        } else {
            // Speeding up is capped so a nudge stacked on a large stretch never
            // takes the incoming deck past its ceiling.
            let headroom = MAX_TOTAL_SPEED_UP / base;
            if headroom <= 1.0 {
                return None;
            }
            (1.0 + PHASE_NUDGE).min(headroom)
        };
        let seconds = (median.abs() / (base * (factor - 1.0).abs()))
            .clamp(0.001, PHASE_MAX_NUDGE.as_secs_f64());
        self.phase_pulse_until = Some(now + Duration::from_secs_f64(seconds));
        Some(base * factor)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TempoRamp {
    pub started_at: Instant,
    pub from: f64,
    pub duration: f64,
    paused_at: Option<Instant>,
    paused_total: Duration,
}

impl TempoRamp {
    pub fn new(from: f64, duration: f64) -> Self {
        Self {
            started_at: Instant::now(),
            from,
            duration,
            paused_at: None,
            paused_total: Duration::ZERO,
        }
    }

    fn elapsed(&self) -> Duration {
        let now = self.paused_at.unwrap_or_else(Instant::now);
        now.saturating_duration_since(self.started_at)
            .saturating_sub(self.paused_total)
    }

    pub fn speed(&self) -> Option<f64> {
        let progress = (self.elapsed().as_secs_f64() / self.duration).clamp(0.0, 1.0);
        if progress >= 1.0 {
            return None;
        }
        Some(ramp(self.from, 1.0, progress))
    }

    pub fn pause(&mut self) {
        if self.paused_at.is_none() {
            self.paused_at = Some(Instant::now());
        }
    }

    pub fn resume(&mut self) {
        if let Some(paused_at) = self.paused_at.take() {
            self.paused_total += paused_at.elapsed();
        }
    }
}

#[derive(Default)]
pub struct MixState {
    pub cache: HashMap<String, Arc<TrackAnalysis>>,
    pub prepared: HashMap<String, PreparedTrack>,
    pub pending: HashSet<String>,
    /// Track pairs whose incoming deck could not be armed, so we stop retrying them.
    pub failed_plans: HashSet<(String, String)>,
    /// Prepared vocal-safe outgoing clips, keyed by the transition they belong to.
    pub stems: Option<StemTransition>,
    pub stem_pending: Option<(String, String)>,
    /// Track pairs whose stem preparation failed, so normal Automix is used.
    pub stem_failed: HashSet<(String, String)>,
    pub plan: Option<MixPlan>,
    pub transition: Option<Transition>,
    pub tempo_ramp: Option<TempoRamp>,
}

impl MixState {
    pub fn analysis(&self, video_id: &str) -> Option<Arc<TrackAnalysis>> {
        self.cache.get(video_id).cloned()
    }

    pub fn prepared_track(&self, video_id: &str) -> Option<PreparedTrack> {
        self.prepared.get(video_id).cloned()
    }

    pub fn stem_for(&self, plan: &MixPlan) -> Option<StemTransition> {
        self.stems
            .as_ref()
            .filter(|stems| stems.matches_plan(plan))
            .cloned()
    }

    pub fn mark_stem_pending(&mut self, plan: &MixPlan) -> bool {
        let pair = (
            plan.outgoing_video_id.clone(),
            plan.incoming_video_id.clone(),
        );
        if self.stem_pending.is_some() || self.stem_failed.contains(&pair) {
            return false;
        }
        self.stem_pending = Some(pair);
        true
    }

    pub fn finish_stem_pending(&mut self, outgoing_video_id: &str, incoming_video_id: &str) {
        if self
            .stem_pending
            .as_ref()
            .is_some_and(|(outgoing, incoming)| {
                outgoing == outgoing_video_id && incoming == incoming_video_id
            })
        {
            self.stem_pending = None;
        }
    }

    pub fn fail_stems(&mut self, outgoing_video_id: String, incoming_video_id: String) {
        if self.stems.as_ref().is_some_and(|stems| {
            stems.outgoing_video_id == outgoing_video_id
                && stems.incoming_video_id == incoming_video_id
        }) {
            self.stems = None;
        }
        self.stem_failed
            .insert((outgoing_video_id, incoming_video_id));
    }

    pub fn mark_pending(&mut self, video_id: String) -> bool {
        self.pending.insert(video_id)
    }

    pub fn finish_pending(&mut self, video_id: &str) {
        self.pending.remove(video_id);
    }

    pub fn insert_analysis(&mut self, video_id: String, analysis: TrackAnalysis) {
        self.cache.insert(video_id, Arc::new(analysis));
    }

    pub fn insert_prepared(&mut self, track: PreparedTrack) {
        self.cache
            .insert(track.video_id.clone(), Arc::clone(&track.analysis));
        self.prepared.insert(track.video_id.clone(), track);
    }

    /// Keeps the cache bounded to what the current and next tracks can need.
    pub fn retain_tracks(&mut self, keep: &[String]) {
        let wanted = |video_id: &String| keep.iter().any(|id| id == video_id);
        self.prepared.retain(|video_id, _| wanted(video_id));
        self.cache.retain(|video_id, _| wanted(video_id));
        self.failed_plans
            .retain(|(outgoing, incoming)| wanted(outgoing) || wanted(incoming));
        if self.stems.as_ref().is_some_and(|stems| {
            !wanted(&stems.outgoing_video_id) || !wanted(&stems.incoming_video_id)
        }) {
            self.stems = None;
        }
        self.stem_failed
            .retain(|(outgoing, incoming)| wanted(outgoing) || wanted(incoming));
    }
}

/// Decodes a stream URL to mono 44.1 kHz PCM with mpv, then analyses it.
pub fn analyze_url(url: &str) -> Result<TrackAnalysis, String> {
    let path = temp_wav_path();
    let result = decode_to_wav(url, &path).and_then(|()| analyze_wav(&path));
    let _ = fs::remove_file(&path);
    result
}

pub async fn analyze_url_async(url: String) -> Result<TrackAnalysis, String> {
    tokio::task::spawn_blocking(move || analyze_url(&url))
        .await
        .map_err(|error| format!("analysis task failed: {error}"))?
}

/// Resolves a track's stream and derives both its analysis and playback information.
pub async fn prepare_track(
    ytmusic: YTMusic,
    video_id: String,
    sync_history: bool,
) -> Result<PreparedTrack, String> {
    let stream = ytmusic
        .get_audio_stream(&video_id, sync_history)
        .await
        .map_err(|error| error.to_string())?;
    let url = stream.url;
    let analysis = match load_cached(&video_id) {
        Some(analysis) => analysis,
        None => {
            let analysis = analyze_url_async(url.clone()).await?;
            store_cached(&video_id, &analysis);
            analysis
        }
    };
    Ok(PreparedTrack {
        video_id,
        analysis: Arc::new(analysis),
        stream: PreparedStream {
            url,
            tracking: stream.tracking,
            views: stream.views,
            likes: stream.likes,
        },
    })
}

fn temp_wav_path() -> PathBuf {
    let id = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ytui-mix-{}-{id}.wav", std::process::id()))
}

fn decode_to_wav(url: &str, path: &Path) -> Result<(), String> {
    let mut command = Command::new("mpv");
    command
        .arg("--no-video")
        .arg("--msg-level=all=error")
        .arg("--audio-channels=stereo")
        .arg(format!("--audio-samplerate={ANALYSIS_SAMPLE_RATE}"))
        .arg(format!("--o={}", path.display()))
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Analysis may be detached when ytui quits; don't leave a decoder behind.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start the audio decoder: {error}"))?;

    let deadline = Instant::now() + ANALYSIS_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => {
                return Err(format!("audio decoder exited with {status}"));
            }
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("audio analysis timed out".to_owned());
            }
            Err(error) => return Err(format!("could not wait for the audio decoder: {error}")),
        }
    }
    Ok(())
}

fn analyze_wav(path: &Path) -> Result<TrackAnalysis, String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|error| format!("could not read decoded audio: {error}"))?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels);
    if !(1..=2).contains(&channels) {
        return Err(format!(
            "decoded audio has {} channels, expected mono or stereo",
            spec.channels
        ));
    }
    let mut samples = Vec::with_capacity(reader.len() as usize);
    for sample in reader.samples::<i16>() {
        let sample = sample.map_err(|error| format!("could not decode audio: {error}"))?;
        samples.push(sample);
    }
    // mpv's encoder pads the tail with zero samples; dropping whole silent
    // frames keeps the track duration (and the end-of-track blend) accurate.
    while samples.len() >= channels
        && samples[samples.len() - channels..]
            .iter()
            .all(|sample| *sample == 0)
    {
        samples.truncate(samples.len() - channels);
    }
    let frames = samples.len() / channels;
    if frames < ANALYSIS_SAMPLE_RATE as usize * 8 {
        return Err("track is too short to analyse".to_owned());
    }

    let mut mono = Vec::with_capacity(frames);
    for frame in samples.chunks_exact(channels) {
        let sum = frame.iter().map(|sample| i32::from(*sample)).sum::<i32>();
        mono.push(sum as f32 / (channels as f32 * 32768.0));
    }
    let vocal = vocal::analyze(&samples, channels).unwrap_or(VocalCurve {
        values: Vec::new(),
        hop_seconds: 0.0,
    });
    analyze_samples(&mono, vocal)
}

/// Analyses mono PCM samples captured at [`ANALYSIS_SAMPLE_RATE`].
fn analyze_samples(samples: &[f32], vocal: VocalCurve) -> Result<TrackAnalysis, String> {
    if samples.len() < ANALYSIS_SAMPLE_RATE as usize * 8 {
        return Err("track is too short to analyse".to_owned());
    }
    // The WAV length is the real media duration; stratum's metadata duration is
    // measured after silence trimming and would misplace the end-of-track blend.
    let duration = samples.len() as f64 / f64::from(ANALYSIS_SAMPLE_RATE);

    let result = analyze_audio(samples, ANALYSIS_SAMPLE_RATE, &AnalysisConfig::default())
        .map_err(|error| format!("audio analysis failed: {error}"))?;
    let (energy_curve, bass_energy_curve) = energy_curves(samples);

    Ok(TrackAnalysis {
        version: ANALYSIS_VERSION,
        bpm: result.bpm,
        bpm_confidence: result.bpm_confidence,
        grid_stability: result.grid_stability,
        key_name: result.key.map(|key| key.name()),
        key_camelot: result.key.map(|key| key.alphanumeric().to_owned()),
        duration,
        beats: result.beat_grid.beats,
        downbeats: result.beat_grid.downbeats,
        bars: result.beat_grid.bars,
        vocal_activity: vocal.values,
        vocal_hop_seconds: vocal.hop_seconds,
        energy_curve,
        bass_energy_curve,
        energy_hop_seconds: ENERGY_HOP_SECONDS,
    })
}

/// Full-band and low-band RMS curves on a fixed hop.
fn energy_curves(samples: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let hop = (f64::from(ANALYSIS_SAMPLE_RATE) * ENERGY_HOP_SECONDS).round() as usize;
    if hop == 0 || samples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // A second-order Butterworth low-pass at the bass corner. The low curve is
    // only used to place the low-end handover, so a simple filter is enough.
    let (b0, b1, b2, a1, a2) = low_pass_coefficients(200.0, f64::from(ANALYSIS_SAMPLE_RATE));
    let mut full = Vec::with_capacity(samples.len() / hop + 1);
    let mut low = Vec::with_capacity(samples.len() / hop + 1);
    let (mut full_sum, mut low_sum, mut count) = (0.0_f64, 0.0_f64, 0_usize);
    let (mut z1, mut z2) = (0.0_f64, 0.0_f64);
    for sample in samples {
        let x = f64::from(*sample);
        let w = x - a1 * z1 - a2 * z2;
        let y = b0 * w + b1 * z1 + b2 * z2;
        z2 = z1;
        z1 = w;
        full_sum += x * x;
        low_sum += y * y;
        count += 1;
        if count == hop {
            let divisor = hop as f64;
            full.push((full_sum / divisor).sqrt() as f32);
            low.push((low_sum / divisor).sqrt() as f32);
            full_sum = 0.0;
            low_sum = 0.0;
            count = 0;
        }
    }
    if count > 0 {
        let divisor = count as f64;
        full.push((full_sum / divisor).sqrt() as f32);
        low.push((low_sum / divisor).sqrt() as f32);
    }
    (full, low)
}

fn low_pass_coefficients(cutoff_hz: f64, sample_rate: f64) -> (f64, f64, f64, f64, f64) {
    let omega = std::f64::consts::TAU * cutoff_hz / sample_rate;
    let cos = omega.cos();
    let alpha = omega.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
    let a0 = 1.0 + alpha;
    (
        (1.0 - cos) / 2.0 / a0,
        (1.0 - cos) / a0,
        (1.0 - cos) / 2.0 / a0,
        -2.0 * cos / a0,
        (1.0 - alpha) / a0,
    )
}

fn cache_directory() -> Option<PathBuf> {
    dirs::cache_dir().map(|directory| directory.join("ytui").join("mix"))
}

fn cache_path(video_id: &str) -> Option<PathBuf> {
    if video_id.is_empty()
        || !video_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
    {
        return None;
    }
    cache_directory().map(|directory| directory.join(format!("{video_id}.json")))
}

pub fn load_cached(video_id: &str) -> Option<TrackAnalysis> {
    let path = cache_path(video_id)?;
    let contents = fs::read_to_string(path).ok()?;
    let analysis: TrackAnalysis = serde_json::from_str(&contents).ok()?;
    (analysis.version == ANALYSIS_VERSION).then_some(analysis)
}

fn store_cached(video_id: &str, analysis: &TrackAnalysis) {
    let Some(path) = cache_path(video_id) else {
        return;
    };
    let Some(directory) = path.parent() else {
        return;
    };
    if fs::create_dir_all(directory).is_err() {
        return;
    }
    if let Ok(contents) = serde_json::to_string(analysis) {
        let _ = fs::write(path, contents);
    }
}

/// Persists an analysis produced elsewhere (for example by the current track's worker).
pub fn remember_analysis(video_id: &str, analysis: &TrackAnalysis) {
    store_cached(video_id, analysis);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysis(bpm: f32, stability: f32, duration: f64) -> TrackAnalysis {
        let beat = 60.0 / bpm;
        let beats = (0..(duration as f32 / beat) as usize)
            .map(|index| index as f32 * beat + 0.1)
            .collect::<Vec<_>>();
        let downbeats = beats.iter().copied().step_by(4).collect::<Vec<_>>();
        let bars = downbeats.clone();
        TrackAnalysis {
            version: ANALYSIS_VERSION,
            bpm,
            bpm_confidence: 0.9,
            grid_stability: stability,
            key_name: Some("A minor".to_owned()),
            key_camelot: Some("8A".to_owned()),
            duration,
            beats,
            downbeats,
            bars,
            vocal_activity: Vec::new(),
            vocal_hop_seconds: 0.0,
            energy_curve: Vec::new(),
            bass_energy_curve: Vec::new(),
            energy_hop_seconds: 0.0,
        }
    }

    fn empty_vocal() -> VocalCurve {
        VocalCurve {
            values: Vec::new(),
            hop_seconds: 0.0,
        }
    }

    /// Builds a click track with a decaying 1 kHz transient on every beat plus a
    /// steady bass tone, so the tempo tracker has an unambiguous grid.
    fn synthetic_click_track(bpm: f64, seconds: f64) -> Vec<f32> {
        let rate = f64::from(ANALYSIS_SAMPLE_RATE);
        let beat = 60.0 / bpm;
        let total = (seconds * rate) as usize;
        (0..total)
            .map(|index| {
                let t = index as f64 / rate;
                let phase = t % beat;
                let click =
                    0.6 * (std::f64::consts::TAU * 1000.0 * t).sin() * (-40.0 * phase).exp();
                let bass = 0.4 * (std::f64::consts::TAU * 60.0 * t).sin();
                (click + bass) as f32
            })
            .collect()
    }

    #[test]
    fn rejects_audio_shorter_than_the_analysis_window() {
        let samples = vec![0.0; ANALYSIS_SAMPLE_RATE as usize * 4];
        assert!(analyze_samples(&samples, empty_vocal()).is_err());
    }

    #[test]
    #[ignore = "slow full-signal DSP sanity check"]
    fn analyzes_a_synthetic_120_bpm_track() {
        let samples = synthetic_click_track(120.0, 45.0);
        let analysis = analyze_samples(&samples, empty_vocal()).expect("analysis");
        assert!(
            (analysis.bpm - 120.0).abs() < 1.0,
            "detected {} BPM (confidence {}, stability {})",
            analysis.bpm,
            analysis.bpm_confidence,
            analysis.grid_stability
        );
        assert!(!analysis.downbeats.is_empty());
        assert!(analysis.usable());
        assert!((analysis.duration - 45.0).abs() < 0.01);
    }

    #[test]
    fn equal_power_gains_keep_power_constant() {
        for step in 0..=20 {
            let progress = f64::from(step) / 20.0;
            let (out, incoming) = equal_power_gains(progress);
            let power = out * out + incoming * incoming;
            assert!((power - 1.0).abs() < 1e-9, "power at {progress}: {power}");
        }
    }

    #[test]
    fn separated_stems_skip_the_vocal_clash_ride() {
        // Normal Automix uses the measured clash to shape the blend.
        assert_eq!(shaping_clash(true, false, 0.7), 0.7);
        // Disabling vocal separation ignores it entirely.
        assert_eq!(shaping_clash(false, false, 0.7), 0.0);
        // Active stems already handled the clash, so no second shaping pass.
        assert_eq!(shaping_clash(true, true, 0.7), 0.0);
        assert_eq!(shaping_clash(true, false, 1.5), 1.0);
    }

    #[test]
    fn tempo_matching_prefers_small_changes_and_double_time() {
        let normal = choose_tempo_match(&analysis(120.0, 0.8, 240.0), &analysis(128.0, 0.8, 240.0))
            .expect("normal match");
        assert!((normal.ratio - 0.9375).abs() < 1e-9);
        assert_eq!(normal.mode, TempoMatchMode::Normal);
        assert!(
            choose_tempo_match(&analysis(120.0, 0.8, 240.0), &analysis(70.0, 0.8, 240.0)).is_none()
        );
        assert!(
            choose_tempo_match(&analysis(120.0, 0.8, 240.0), &analysis(175.0, 0.8, 240.0))
                .is_none()
        );
    }

    #[test]
    fn tempo_matching_rejects_a_122_to_136_bpm_stretch() {
        assert!(
            choose_tempo_match(&analysis(122.0, 0.8, 240.0), &analysis(136.0, 0.8, 240.0))
                .is_none()
        );
    }

    #[test]
    fn half_time_matching_requires_stable_bar_structure() {
        let outgoing = analysis(67.0, 0.8, 240.0);
        let incoming = analysis(133.0, 0.8, 240.0);
        let matched = choose_tempo_match(&outgoing, &incoming).expect("half-time match");
        assert_eq!(matched.mode, TempoMatchMode::HalfTime);
        assert!((matched.ratio - 134.0 / 133.0).abs() < 1e-6);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("transition");
        assert_eq!(plan.kind, MixKind::Beatmatched);
        assert_eq!(plan.tempo_match_mode, TempoMatchMode::HalfTime);
        assert_eq!(plan.tempo_label(), "67↔133 BPM · half-time");

        let weak_outgoing = analysis(67.0, 0.4, 240.0);
        assert!(choose_tempo_match(&weak_outgoing, &incoming).is_none());
        let plan = plan_transition("out", &weak_outgoing, 240.0, "in", &incoming, 8, 12.0)
            .expect("filter transition");
        assert_eq!(plan.kind, MixKind::DjFilter);

        let mut irregular = incoming;
        for (index, downbeat) in irregular.downbeats.iter_mut().enumerate() {
            if index % 2 == 1 {
                *downbeat += 0.8;
            }
        }
        assert!(choose_tempo_match(&outgoing, &irregular).is_none());
    }

    #[test]
    fn plans_phrase_aligned_beatmatched_blend() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(128.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        assert_eq!(plan.kind, MixKind::Beatmatched);
        assert_eq!(plan.bars, 8);
        assert!((plan.blend_duration - 16.0).abs() < 0.2);
        assert!((plan.tempo_ratio - 0.9375).abs() < 1e-6);
        assert!(plan.mix_start < 240.0);
        assert!(plan.mix_start + plan.blend_duration <= 240.0);
        assert!((plan.incoming_cue - 0.1).abs() < 1e-5);
        // The blend starts on one of the outgoing track's downbeats.
        assert!(
            outgoing
                .downbeats
                .iter()
                .any(|time| (f64::from(*time) - plan.mix_start).abs() < 1e-4)
        );
    }

    #[test]
    fn falls_back_to_crossfade_without_a_grid() {
        let mut outgoing = analysis(120.0, 0.1, 240.0);
        outgoing.beats.clear();
        outgoing.downbeats.clear();
        let incoming = analysis(128.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        assert_eq!(plan.kind, MixKind::Crossfade);
        assert!((plan.blend_duration - 12.0).abs() < 1e-9);
        assert!((plan.mix_start - (240.0 - 12.0)).abs() < 1e-9);
    }

    #[test]
    fn uses_a_filter_handoff_when_the_tempo_gap_is_too_large() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(175.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        assert_eq!(plan.kind, MixKind::DjFilter);
        assert!((plan.tempo_ratio - 1.0).abs() < 1e-9);
    }

    #[test]
    fn incoming_overlap_never_consumes_the_final_clearance() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(120.0, 0.8, 7.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");

        let incoming_end = plan.incoming_cue + plan.blend_duration * plan.tempo_ratio;
        assert!(
            incoming_end <= incoming.duration - 5.0 + 1e-6,
            "incoming blend ends at {incoming_end:.3}, past the {:.3}s clearance boundary",
            incoming.duration - 5.0,
        );
    }

    #[test]
    fn late_transition_starts_at_the_playback_offset() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(120.0, 0.8, 240.0);
        let mut plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        plan.mix_start = 100.0;
        plan.blend_duration = 8.0;
        plan.incoming_cue = 4.0;
        plan.tempo_ratio = 1.045;

        // Before the blend nothing has elapsed; a late tick or seek moves both
        // decks into the overlap instead of replaying it from zero.
        assert_eq!(plan.start_offset(99.0), 0.0);
        assert!((plan.start_offset(100.25) - 0.25).abs() < 1e-9);
        assert_eq!(plan.start_offset(140.0), 8.0);
        assert!((plan.incoming_position_at(0.25) - 4.26125).abs() < 1e-9);

        assert!(!plan.blend_finished(107.9));
        assert!(plan.blend_finished(108.0));
    }

    #[test]
    fn bass_structure_moves_the_swap_to_the_shared_change() {
        let mut outgoing = analysis(120.0, 0.8, 240.0);
        let mut incoming = analysis(120.0, 0.8, 240.0);
        outgoing.energy_hop_seconds = 0.5;
        outgoing.energy_curve = vec![0.5; 480];
        incoming.energy_hop_seconds = 0.5;
        incoming.energy_curve = vec![0.5; 480];

        // The planned 8-bar overlap runs roughly 220..236s on the outgoing
        // track and 0..16s on the incoming one. Put a clear low-end exchange
        // eight seconds into both windows.
        outgoing.bass_energy_curve = (0..480)
            .map(|index| if index < 456 { 1.0 } else { 0.1 })
            .collect();
        incoming.bass_energy_curve = (0..480)
            .map(|index| if index < 16 { 0.1 } else { 1.0 })
            .collect();

        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        assert_eq!(plan.kind, MixKind::Beatmatched);
        assert!(
            (plan.bass_swap_fraction - 0.5).abs() <= 0.05,
            "bass swap stayed at {:.3} instead of following the shared change",
            plan.bass_swap_fraction,
        );
    }

    #[test]
    fn paused_transitions_do_not_advance() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(128.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        let mut transition = Transition::new(plan);
        let now = Instant::now();
        transition.started_at = Some(now - Duration::from_secs(4));
        transition.paused_at = Some(now - Duration::from_secs(2));
        assert!((transition.elapsed().as_secs_f64() - 2.0).abs() < 0.05);
        transition.resume();
        assert!(transition.elapsed().as_secs_f64() >= 2.0);
        assert!(transition.elapsed().as_secs_f64() < 2.5);
    }

    #[test]
    fn stem_pending_is_single_flight_and_failures_are_sticky() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(128.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        let mut state = MixState::default();
        assert!(state.mark_stem_pending(&plan));
        // A second preparation for the same pair is refused while one runs.
        assert!(!state.mark_stem_pending(&plan));
        state.finish_stem_pending("out", "in");
        state.fail_stems("out".to_owned(), "in".to_owned());
        // A failed pair is never retried for the rest of its session lifetime.
        assert!(!state.mark_stem_pending(&plan));
        assert!(
            state
                .stem_failed
                .contains(&("out".to_owned(), "in".to_owned()))
        );
    }

    #[test]
    fn retaining_tracks_drops_stale_stem_failures() {
        let mut state = MixState::default();
        state.fail_stems("old".to_owned(), "older".to_owned());
        state.fail_stems("keep".to_owned(), "kept".to_owned());
        state.retain_tracks(&["keep".to_owned(), "kept".to_owned()]);
        assert_eq!(state.stem_failed.len(), 1);
        assert!(
            state
                .stem_failed
                .contains(&("keep".to_owned(), "kept".to_owned()))
        );
    }

    #[test]
    fn vocal_overlap_needs_both_tracks_singing() {
        let mut outgoing = analysis(120.0, 0.8, 240.0);
        outgoing.vocal_hop_seconds = 0.1;
        outgoing.vocal_activity = vec![0.9; 40];
        let mut incoming = analysis(120.0, 0.8, 240.0);
        incoming.vocal_hop_seconds = 0.1;
        incoming.vocal_activity = vec![0.1; 40];

        assert_eq!(
            vocal_overlap(&outgoing, &incoming, 0.0, 2.0, 0.0, 1.0),
            Some(0.0)
        );

        incoming.vocal_activity = vec![0.9; 40];
        assert_eq!(
            vocal_overlap(&outgoing, &incoming, 0.0, 2.0, 0.0, 1.0),
            Some(1.0)
        );

        // Incoming is sampled on its own (rate-scaled) timeline: with the
        // incoming singing only for its first second, playing it twice as fast
        // halves how much of the outgoing window hears those vocals.
        incoming.vocal_activity = (0..40)
            .map(|index| if index < 10 { 0.9 } else { 0.1 })
            .collect();
        let slow = vocal_overlap(&outgoing, &incoming, 0.0, 1.9, 0.0, 1.0).unwrap();
        let fast = vocal_overlap(&outgoing, &incoming, 0.0, 1.9, 0.0, 2.0).unwrap();
        assert!(fast < slow, "fast {fast} should be below slow {slow}");
        assert!((fast * 2.0 - slow).abs() < 0.01, "fast {fast}, slow {slow}");
    }

    #[test]
    fn blend_filters_shape_even_a_clean_pair() {
        // The blend is not a bare fade: the outgoing track starts closing and
        // the incoming one enters high-passed even with no vocal collision.
        let (out, incoming) = blend_filters(0.0, 0.0);
        assert!(out.is_none());
        assert!(incoming.is_some());

        let (out, incoming) = blend_filters(1.0, 0.0);
        let out = out.expect("outgoing low-pass by the end");
        assert!(out < 3_000.0, "outgoing should darken, got {out}");
        assert!(
            incoming.is_none(),
            "incoming should be fully open by the end, got {incoming:?}"
        );
    }

    #[test]
    fn blend_filters_harden_with_clash() {
        let (out_clean, _) = blend_filters(0.8, 0.0);
        let (out_hard, _) = blend_filters(0.8, 1.0);
        assert!(out_hard.unwrap() < out_clean.unwrap());

        let (_, in_clean) = blend_filters(0.4, 0.0);
        let (_, in_hard) = blend_filters(0.4, 1.0);
        assert!(in_hard.unwrap() > in_clean.unwrap());
    }

    #[test]
    fn unmatched_tempos_get_a_deep_filter_ride() {
        let (out_start, incoming_start) = filter_transition_filters(0.0, 0.0);
        let (out_moving, _) = filter_transition_filters(0.1, 0.0);
        let (out_end, incoming_end) = filter_transition_filters(1.0, 0.0);
        assert!(
            out_start.is_none(),
            "the outgoing filter must start neutral"
        );
        assert!(out_moving.is_some());
        assert!(incoming_start.is_some());
        assert!(incoming_end.is_none());
        assert!(
            out_end.expect("outgoing filter") < out_moving.expect("outgoing filter"),
            "the outgoing low-pass should close across the handoff",
        );
        assert!(out_end.unwrap() <= 400.0);
    }

    #[test]
    fn new_transitions_start_from_neutral_deck_graphs() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(128.0, 0.8, 240.0);
        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");

        let transition = Transition::new(plan);

        // A non-neutral spawn graph would be restored by mpv on the first seek.
        assert_eq!(transition.last_active_filter, Some(MixFilter::neutral()));
        assert_eq!(transition.last_retiring_filter, Some(MixFilter::neutral()));
    }

    #[test]
    fn insignificant_filter_moves_do_not_trigger_commands() {
        let baseline = MixFilter {
            low_pass_hz: Some(10_000.0),
            high_pass_hz: Some(200.0),
        };
        assert!(!baseline.differs_from(baseline));
        assert!(!baseline.differs_from(MixFilter {
            low_pass_hz: Some(10_020.0),
            high_pass_hz: Some(200.5),
        }));
        assert!(baseline.differs_from(MixFilter {
            low_pass_hz: Some(9_900.0),
            high_pass_hz: Some(200.0),
        }));
        assert!(baseline.differs_from(MixFilter::neutral()));
    }

    #[test]
    fn filter_handoff_brings_the_incoming_deck_up_early() {
        let (outgoing, incoming) = filter_transition_gains(0.4, 0.0);
        let (plain_outgoing, plain_incoming) = equal_power_gains(0.4);
        let incoming_share = incoming / (outgoing + incoming);
        let plain_incoming_share = plain_incoming / (plain_outgoing + plain_incoming);
        assert!(incoming_share > plain_incoming_share);
        assert!(outgoing > incoming);

        let safe = filter_transition_gains(0.4, 1.0);
        let trim = 1.0 / (plain_outgoing + plain_incoming).sqrt();
        assert!((safe.0 - plain_outgoing * trim).abs() < 1e-9);
        assert!((safe.1 - plain_incoming * trim).abs() < 1e-9);
    }

    #[test]
    fn bass_swap_moves_low_end_to_the_incoming_track() {
        let (out, incoming) = bass_swap_high_pass(0.0, 0.7, 32, true);
        assert!(out.is_none());
        assert!(incoming.is_some());

        let (out, incoming) = bass_swap_high_pass(1.0, 0.7, 32, true);
        assert!(out.is_some());
        assert!(incoming.is_none());

        // Inside the half-beat window the two corners cross, so both decks are
        // audible through the handover rather than one being cut abruptly.
        let (out, incoming) = bass_swap_high_pass(0.692, 0.7, 32, true);
        assert!(out.is_some());
        assert!(incoming.is_some());

        // At the swap itself the low end has changed hands: the incoming kick
        // arrives on the one and the outgoing one is gone.
        let (out, incoming) = bass_swap_high_pass(0.7, 0.7, 32, true);
        assert!(out.is_some());
        assert!(incoming.is_none());

        assert_eq!(bass_swap_high_pass(0.0, 0.7, 32, false), (None, None));
    }

    #[test]
    fn dj_faders_hold_the_outgoing_deck_until_the_swap() {
        let (out_at_start, in_at_start) = blend_gains(0.0, 0.0, 0.75);
        assert!((out_at_start - 1.0).abs() < 1e-9);
        assert!(in_at_start.abs() < 1e-9);

        // Before the swap the outgoing deck is still dominant; the trim keeps
        // two faders from summing past full scale, so it sits just under unity.
        let (out_before, in_before) = blend_gains(0.5, 0.0, 0.75);
        assert!(out_before > 0.70, "outgoing at {out_before}");
        assert!(in_before > 0.60, "incoming at {in_before}");

        // At the swap both faders are up, trimmed for headroom.
        let (out_swap, in_swap) = blend_gains(0.75, 0.0, 0.75);
        assert!(out_swap > 0.6 && out_swap < 0.8);
        assert!(in_swap > 0.6 && in_swap < 0.8);

        // Afterwards the outgoing deck falls away and the incoming one finishes
        // alone at full gain.
        let (out_end, in_end) = blend_gains(1.0, 0.0, 0.75);
        assert!(out_end.abs() < 1e-9);
        assert!((in_end - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_vocal_collision_returns_to_equal_power() {
        let (out, incoming) = blend_gains(0.75, 1.0, 0.75);
        let (plain_out, plain_in) = equal_power_gains(0.75);
        let trim = 1.0 / (plain_out + plain_in).sqrt();
        assert!((out - plain_out * trim).abs() < 1e-9);
        assert!((incoming - plain_in * trim).abs() < 1e-9);
    }

    #[test]
    fn the_incoming_drop_lands_inside_the_blend() {
        let mut outgoing = analysis(120.0, 0.8, 240.0);
        let mut incoming = analysis(120.0, 0.8, 240.0);
        // A quiet intro, then a loud arrangement at 20 s on both tracks.
        outgoing.energy_hop_seconds = 0.5;
        outgoing.energy_curve = (0..480)
            .map(|index| {
                let t = index as f64 * 0.5;
                if t < 220.0 {
                    0.3
                } else if t < 228.0 {
                    0.08
                } else {
                    0.0
                }
            })
            .collect();
        incoming.energy_hop_seconds = 0.5;
        incoming.energy_curve = (0..480)
            .map(|index| {
                let t = index as f64 * 0.5;
                if t < 20.0 { 0.2 } else { 0.7 }
            })
            .collect();

        let plan =
            plan_transition("out", &outgoing, 240.0, "in", &incoming, 8, 12.0).expect("plan");
        assert_eq!(plan.kind, MixKind::Beatmatched);
        // The incoming drop at 20 s must sit eight beats before the end of the
        // overlap, so the arrangement lands with room to run rather than being
        // the last thing heard before the handoff.
        let in_beat = 60.0 / f64::from(plan.incoming_bpm);
        let lead = f64::from(plan.overlap_beats.saturating_sub(8));
        let drop = plan.incoming_cue + lead * in_beat;
        assert!((drop - 20.1).abs() < 1.0, "drop at {drop}");
        assert!(plan.incoming_cue > 0.0);
        // The overlap ends at the outgoing energy cliff, not at the file end.
        assert!(plan.mix_start + plan.blend_duration <= 220.6);
    }

    #[test]
    fn content_end_ignores_trailing_silence() {
        let mut analysis = analysis(120.0, 0.8, 240.0);
        analysis.energy_hop_seconds = 0.5;
        analysis.energy_curve = (0..480)
            .map(|index| if index < 400 { 0.5 } else { 0.0 })
            .collect();
        assert!((analysis.content_end() - 200.0).abs() < 0.6);
    }

    #[test]
    fn phase_error_reads_the_offset_between_two_grids() {
        let outgoing = analysis(120.0, 0.8, 240.0);
        let incoming = analysis(120.0, 0.8, 240.0);

        // Both decks on a beat: nothing to correct.
        let on_beat = beat_phase_error(&outgoing, 0.1, &incoming, 0.1, 1.0).unwrap();
        assert!(on_beat.abs() < 1e-6, "on-beat error {on_beat}");

        // Incoming a quarter beat ahead (0.125 s at 120 BPM) reads positive.
        let ahead = beat_phase_error(&outgoing, 0.1, &incoming, 0.225, 1.0).unwrap();
        assert!((ahead - 0.125).abs() < 1e-6, "ahead {ahead}");

        // Behind reads negative, wrapped to the short side of the beat.
        let behind = beat_phase_error(&outgoing, 0.1, &incoming, -0.025, 1.0).unwrap();
        assert!((behind + 0.125).abs() < 1e-6, "behind {behind}");

        // More than a third of a beat apart is a grid disagreement, not drift.
        assert!(beat_phase_error(&outgoing, 0.1, &incoming, 0.35, 1.0).is_none());
    }

    fn beatmatched_plan(blend_duration: f64) -> MixPlan {
        MixPlan {
            outgoing_video_id: "out".to_owned(),
            incoming_video_id: "in".to_owned(),
            outgoing_bpm: 130.0,
            incoming_bpm: 130.0,
            tempo_ratio: 1.0,
            tempo_match_mode: TempoMatchMode::Normal,
            mix_start: 100.0,
            incoming_cue: 0.0,
            blend_duration,
            bars: ((blend_duration / (4.0 * 60.0 / 130.0)).round() as u32).max(1),
            kind: MixKind::Beatmatched,
            vocal_overlap: 0.0,
            bass_swap_fraction: 0.75,
            overlap_beats: ((blend_duration / (60.0 / 130.0)).round() as u32).max(1),
        }
    }

    #[test]
    fn short_blends_skip_the_phase_nudge() {
        let outgoing = analysis(130.0, 0.9, 240.0);
        let incoming = analysis(130.0, 0.9, 240.0);
        let now = Instant::now();

        // A long overlap eventually nudges the late incoming deck.
        let mut long = Transition::new(beatmatched_plan(8.0));
        long.started_at = Some(now);
        long.next_phase_check = None;
        let mut long_speed = None;
        for _ in 0..PHASE_LOCK_SAMPLES {
            long_speed = long.phase_lock_speed(&outgoing, 10.1, &incoming, 10.15, now);
        }
        assert!(long_speed.is_some(), "a long blend should still phase-lock");

        // A one-bar blend is over before a nudge could settle, so it stays put.
        let mut short = Transition::new(beatmatched_plan(1.846));
        short.started_at = Some(now);
        short.next_phase_check = None;
        for _ in 0..PHASE_LOCK_SAMPLES * 2 {
            assert!(
                short
                    .phase_lock_speed(&outgoing, 10.1, &incoming, 10.15, now)
                    .is_none(),
                "short blends must keep their plain tempo match"
            );
        }
    }
}
