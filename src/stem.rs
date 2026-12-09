//! Experimental MDX-Net separation for vocal-safe Automix transitions.
//!
//! The model is UVR-MDX-NET-Inst_HQ_5, distributed by Ultimate Vocal Remover.
//! UVR asks third-party applications using its MIT-licensed models to credit UVR
//! and its developers: https://github.com/Anjok07/ultimatevocalremovergui
//!
//! Only the outgoing overlap is separated. The prepared clip is a stereo mix
//! that fades between the separated instrumental and the original mixture, so
//! the outgoing vocal can be ducked smoothly while the rest of the track is
//! untouched. If anything here fails, Automix keeps using its normal decks.

use crate::mix::MixPlan;
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const SAMPLE_RATE: u32 = 44_100;
const FFT_SIZE: usize = 5120;
const HOP_SIZE: usize = 1024;
const FREQUENCY_BINS: usize = 2560;
const MODEL_FRAMES: usize = 256;
const MODEL_CHANNELS: usize = 4;
const CHUNK_SAMPLES: usize = HOP_SIZE * (MODEL_FRAMES - 1);
const TRIM_SAMPLES: usize = FFT_SIZE / 2;
const GENERATED_SAMPLES: usize = CHUNK_SAMPLES - 2 * TRIM_SAMPLES;
const OVERLAP: f64 = 0.25;
const STEP_SAMPLES: usize = ((1.0 - OVERLAP) * CHUNK_SAMPLES as f64) as usize;
const COMPENSATION: f32 = 1.01;
const EXTRA_SOURCE_SECONDS: f64 = 2.0;
const MODEL_TIMEOUT: Duration = Duration::from_secs(180);
/// Keep the cache small enough that the low-resource target never has to hold
/// more than a handful of prepared clips.
const STEM_CACHE_MAX_FILES: usize = 8;
const STEM_CACHE_MAX_AGE: Duration = Duration::from_secs(60 * 60 * 24 * 14);
/// A `.part` file is only present while a clip is being written, so anything
/// older than this was left behind by an interrupted run.
const STEM_CACHE_STALE_PART_AGE: Duration = Duration::from_secs(60 * 60);

const MODEL_FILENAME: &str = "UVR-MDX-NET-Inst_HQ_5.onnx";
const MODEL_URL: &str = "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/UVR-MDX-NET-Inst_HQ_5.onnx";
const MODEL_SHA256: &str = "811cb24095d865763752310848b7ec86aeede0626cb05749ab35350e46897000";

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct StemTransition {
    pub outgoing_video_id: String,
    pub incoming_video_id: String,
    pub path: PathBuf,
    mix_start: f64,
    incoming_cue: f64,
    blend_duration: f64,
    tempo_ratio: f64,
    vocal_overlap: f64,
}

impl StemTransition {
    pub fn matches_plan(&self, plan: &MixPlan) -> bool {
        self.outgoing_video_id == plan.outgoing_video_id
            && self.incoming_video_id == plan.incoming_video_id
            && close(self.mix_start, plan.mix_start)
            && close(self.incoming_cue, plan.incoming_cue)
            && close(self.blend_duration, plan.blend_duration)
            && close(self.tempo_ratio, plan.tempo_ratio)
            && close(self.vocal_overlap, plan.vocal_overlap)
    }
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() <= 0.001
}

/// Decodes and separates just the outgoing region needed by one transition.
///
/// Any error is returned to Automix, which keeps using its normal streaming
/// transition. Files are installed atomically and can be reused after restart.
pub fn prepare_transition(url: &str, plan: &MixPlan) -> Result<StemTransition, String> {
    if !supports_prebuilt_ort() {
        return Err("stemmed transitions require AVX2 on this ONNX Runtime build".to_owned());
    }
    let directory = stem_cache_directory()
        .ok_or_else(|| "no cache directory for transition stems".to_owned())?;
    fs::create_dir_all(&directory)
        .map_err(|error| format!("could not create the stem cache: {error}"))?;
    prune_stem_cache(&directory);
    let key = transition_key(plan);
    let path = directory.join(format!("{key}-out.wav"));
    if valid_stem_file(&path) {
        return Ok(StemTransition {
            outgoing_video_id: plan.outgoing_video_id.clone(),
            incoming_video_id: plan.incoming_video_id.clone(),
            path,
            mix_start: plan.mix_start,
            incoming_cue: plan.incoming_cue,
            blend_duration: plan.blend_duration,
            tempo_ratio: plan.tempo_ratio,
            vocal_overlap: plan.vocal_overlap,
        });
    }

    let duration = plan.blend_duration + EXTRA_SOURCE_SECONDS;
    let deadline = Instant::now() + preparation_timeout(duration);
    let mut model = StemModel::load()?;
    prepare_clip(
        &mut model,
        url,
        plan.mix_start,
        duration,
        vocal_gain(plan),
        &path,
        deadline,
    )?;

    Ok(StemTransition {
        outgoing_video_id: plan.outgoing_video_id.clone(),
        incoming_video_id: plan.incoming_video_id.clone(),
        path,
        mix_start: plan.mix_start,
        incoming_cue: plan.incoming_cue,
        blend_duration: plan.blend_duration,
        tempo_ratio: plan.tempo_ratio,
        vocal_overlap: plan.vocal_overlap,
    })
}

pub async fn prepare_transition_async(
    url: String,
    plan: MixPlan,
) -> Result<StemTransition, String> {
    tokio::task::spawn_blocking(move || prepare_transition(&url, &plan))
        .await
        .map_err(|error| format!("stem preparation task failed: {error}"))?
}

/// The fraction of the overlap where both tracks are estimated to be singing
/// becomes the amount of outgoing vocal to remove. At 0 the clip is the
/// original mixture; at 1 it is the separated instrumental.
fn vocal_gain(plan: &MixPlan) -> f32 {
    (1.0 - plan.vocal_overlap.clamp(0.0, 1.0)) as f32
}

fn preparation_timeout(duration: f64) -> Duration {
    Duration::from_secs_f64((duration * 3.5).clamp(90.0, 600.0))
}

fn prepare_clip(
    model: &mut StemModel,
    url: &str,
    start_seconds: f64,
    duration_seconds: f64,
    vocal_gain: f32,
    output: &Path,
    deadline: Instant,
) -> Result<(), String> {
    if valid_stem_file(output) {
        return Ok(());
    }
    if Instant::now() >= deadline {
        return Err("stem preparation timed out".to_owned());
    }
    let decoded = temp_wav_path();
    let result =
        decode_clip(url, start_seconds, duration_seconds, &decoded, deadline).and_then(|()| {
            let mixture = read_stereo_wav(&decoded)?;
            if Instant::now() >= deadline {
                return Err("stem preparation timed out".to_owned());
            }
            let instrumental = demix(model, &mixture, deadline)?;
            write_transition_wav(output, &mixture, &instrumental, vocal_gain)
        });
    let _ = fs::remove_file(decoded);
    result
}

struct StemModel {
    _environment: ort::environment::Environment,
    session: ort::session::Session,
}

impl StemModel {
    fn load() -> Result<Self, String> {
        let path = ensure_model()?;
        let environment = crate::onnx::environment()?;
        let session = ort::session::Session::builder(&environment)
            .map_err(|error| format!("could not configure the stem model: {error}"))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|error| format!("could not configure the stem model: {error}"))?
            .with_intra_threads(2)
            .map_err(|error| format!("could not configure the stem model: {error}"))?
            .commit_from_file(path)
            .map_err(|error| format!("could not load the stem model: {error}"))?;
        Ok(Self {
            _environment: environment,
            session,
        })
    }

    fn run(&mut self, input: &[f32]) -> Result<Vec<f32>, String> {
        let tensor = ort::value::TensorRef::from_array_view((
            [1_usize, MODEL_CHANNELS, FREQUENCY_BINS, MODEL_FRAMES],
            input,
        ))
        .map_err(|error| format!("could not build the stem model input: {error}"))?;
        let outputs = self
            .session
            .run(ort::inputs!["input" => tensor])
            .map_err(|error| format!("stem model inference failed: {error}"))?;
        let (_, output) = outputs["output"]
            .try_extract_tensor::<f32>()
            .map_err(|error| format!("could not read the stem model output: {error}"))?;
        if output.len() != input.len() {
            return Err("stem model returned an unexpected tensor size".to_owned());
        }
        Ok(output.to_vec())
    }
}

struct Fourier {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
}

impl Fourier {
    fn new() -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(FFT_SIZE);
        let inverse = planner.plan_fft_inverse(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|index| 0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / FFT_SIZE as f32).cos())
            .collect();
        Self {
            forward,
            inverse,
            window,
        }
    }
}

fn demix(
    model: &mut StemModel,
    mixture: &[Vec<f32>; 2],
    deadline: Instant,
) -> Result<[Vec<f32>; 2], String> {
    let sample_count = mixture[0].len();
    if sample_count == 0 || mixture[1].len() != sample_count {
        return Err("decoded stem input is empty or unbalanced".to_owned());
    }
    let pad = GENERATED_SAMPLES + TRIM_SAMPLES - sample_count % GENERATED_SAMPLES;
    let padded_count = TRIM_SAMPLES + sample_count + pad;
    let mut result = [vec![0.0_f32; padded_count], vec![0.0_f32; padded_count]];
    let mut divider = vec![0.0_f32; padded_count];
    let fourier = Fourier::new();
    let mut start = 0_usize;

    while start < padded_count {
        if Instant::now() >= deadline {
            return Err("stem preparation timed out".to_owned());
        }
        let actual = CHUNK_SAMPLES.min(padded_count - start);
        let mut chunk = [vec![0.0_f32; CHUNK_SAMPLES], vec![0.0_f32; CHUNK_SAMPLES]];
        for channel in 0..2 {
            for (offset, sample) in chunk[channel].iter_mut().take(actual).enumerate() {
                let padded_index = start + offset;
                if let Some(source_index) = padded_index.checked_sub(TRIM_SAMPLES)
                    && source_index < sample_count
                {
                    *sample = mixture[channel][source_index];
                }
            }
        }
        let input = stft(&chunk, &fourier);
        let output = model.run(&input)?;
        let predicted = istft(&output, &fourier);
        for offset in 0..actual {
            let overlap = symmetric_hann(offset, actual);
            result[0][start + offset] += predicted[0][offset] * overlap;
            result[1][start + offset] += predicted[1][offset] * overlap;
            divider[start + offset] += overlap;
        }
        start += STEP_SAMPLES;
    }

    let mut instrumental = [vec![0.0_f32; sample_count], vec![0.0_f32; sample_count]];
    for channel in 0..2 {
        for (index, sample) in instrumental[channel].iter_mut().enumerate() {
            let padded_index = index + TRIM_SAMPLES;
            let weight = divider[padded_index];
            if weight > 1e-8 {
                *sample = result[channel][padded_index] / weight;
            }
        }
    }
    Ok(instrumental)
}

fn stft(chunk: &[Vec<f32>; 2], fourier: &Fourier) -> Vec<f32> {
    let mut input = vec![0.0_f32; MODEL_CHANNELS * FREQUENCY_BINS * MODEL_FRAMES];
    let mut buffer = vec![Complex::new(0.0_f32, 0.0); FFT_SIZE];
    for channel in 0..2 {
        for frame in 0..MODEL_FRAMES {
            for (index, value) in buffer.iter_mut().enumerate() {
                let position = frame * HOP_SIZE + index;
                let source = reflect(
                    position as isize - TRIM_SAMPLES as isize,
                    CHUNK_SAMPLES as isize,
                );
                *value = Complex::new(chunk[channel][source] * fourier.window[index], 0.0);
            }
            fourier.forward.process(&mut buffer);
            for bin in 3..FREQUENCY_BINS {
                input[((channel * 2) * FREQUENCY_BINS + bin) * MODEL_FRAMES + frame] =
                    buffer[bin].re;
                input[((channel * 2 + 1) * FREQUENCY_BINS + bin) * MODEL_FRAMES + frame] =
                    buffer[bin].im;
            }
        }
    }
    input
}

fn istft(output: &[f32], fourier: &Fourier) -> [Vec<f32>; 2] {
    let padded_count = CHUNK_SAMPLES + 2 * TRIM_SAMPLES;
    let mut signal = [vec![0.0_f32; padded_count], vec![0.0_f32; padded_count]];
    let mut weight = vec![0.0_f32; padded_count];
    let mut buffer = vec![Complex::new(0.0_f32, 0.0); FFT_SIZE];
    for channel in 0..2 {
        for frame in 0..MODEL_FRAMES {
            buffer.fill(Complex::new(0.0, 0.0));
            for bin in 0..FREQUENCY_BINS {
                let real = output[((channel * 2) * FREQUENCY_BINS + bin) * MODEL_FRAMES + frame];
                let imaginary =
                    output[((channel * 2 + 1) * FREQUENCY_BINS + bin) * MODEL_FRAMES + frame];
                buffer[bin] = Complex::new(real, imaginary);
                if bin > 0 {
                    buffer[FFT_SIZE - bin] = Complex::new(real, -imaginary);
                }
            }
            fourier.inverse.process(&mut buffer);
            let start = frame * HOP_SIZE;
            for index in 0..FFT_SIZE {
                signal[channel][start + index] +=
                    buffer[index].re / FFT_SIZE as f32 * fourier.window[index];
                if channel == 0 {
                    weight[start + index] += fourier.window[index] * fourier.window[index];
                }
            }
        }
    }
    for channel in &mut signal {
        for (sample, divisor) in channel.iter_mut().zip(&weight) {
            if *divisor > 1e-8 {
                *sample /= *divisor;
            }
        }
    }
    [
        signal[0][TRIM_SAMPLES..TRIM_SAMPLES + CHUNK_SAMPLES].to_vec(),
        signal[1][TRIM_SAMPLES..TRIM_SAMPLES + CHUNK_SAMPLES].to_vec(),
    ]
}

fn reflect(index: isize, length: isize) -> usize {
    if length <= 1 {
        return 0;
    }
    let period = 2 * length - 2;
    let mut wrapped = index % period;
    if wrapped < 0 {
        wrapped += period;
    }
    if wrapped >= length {
        (period - wrapped) as usize
    } else {
        wrapped as usize
    }
}

fn symmetric_hann(index: usize, length: usize) -> f32 {
    if length <= 1 {
        return 1.0;
    }
    0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / (length - 1) as f32).cos()
}

fn read_stereo_wav(path: &Path) -> Result<[Vec<f32>; 2], String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|error| format!("could not read the stem input: {error}"))?;
    let spec = reader.spec();
    if spec.channels != 2 || spec.sample_rate != SAMPLE_RATE || spec.bits_per_sample != 16 {
        return Err("stem input is not stereo 44.1 kHz signed 16-bit PCM".to_owned());
    }
    let mut channels = [Vec::new(), Vec::new()];
    for (index, sample) in reader.samples::<i16>().enumerate() {
        let sample = sample.map_err(|error| format!("could not decode the stem input: {error}"))?;
        channels[index % 2].push(f32::from(sample) / 32768.0);
    }
    Ok(channels)
}

fn transition_sample(mixture: f32, instrumental: f32, vocal_gain: f32) -> f32 {
    let instrumental = instrumental * COMPENSATION;
    instrumental + (mixture - instrumental) * vocal_gain
}

fn write_transition_wav(
    path: &Path,
    mixture: &[Vec<f32>; 2],
    instrumental: &[Vec<f32>; 2],
    vocal_gain: f32,
) -> Result<(), String> {
    let temporary = path.with_extension("wav.part");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&temporary, spec)
        .map_err(|error| format!("could not create the stem clip: {error}"))?;
    for index in 0..mixture[0].len() {
        for channel in 0..2 {
            let sample = transition_sample(
                mixture[channel][index],
                instrumental[channel][index],
                vocal_gain,
            );
            writer
                .write_sample(float_to_pcm(sample))
                .map_err(|error| format!("could not write the stem clip: {error}"))?;
        }
    }
    writer
        .finalize()
        .map_err(|error| format!("could not finish the stem clip: {error}"))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("could not install the stem clip: {error}"))
}

fn float_to_pcm(sample: f32) -> i16 {
    (sample.clamp(-1.0, 32767.0 / 32768.0) * 32768.0).round() as i16
}

fn decode_clip(
    url: &str,
    start: f64,
    duration: f64,
    path: &Path,
    deadline: Instant,
) -> Result<(), String> {
    let mut command = Command::new("mpv");
    command
        .arg("--no-video")
        .arg("--msg-level=all=error")
        .arg("--audio-channels=stereo")
        .arg(format!("--audio-samplerate={SAMPLE_RATE}"))
        .arg(format!("--start={}", start.max(0.0)))
        .arg(format!("--length={}", duration.max(1.0)))
        .arg(format!("--o={}", path.display()))
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start the stem decoder: {error}"))?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("stem decoder exited with {status}")),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("stem decoder timed out".to_owned());
            }
            Err(error) => return Err(format!("could not wait for the stem decoder: {error}")),
        }
    }
}

fn transition_key(plan: &MixPlan) -> String {
    let identity = format!(
        "v2:{}:{}:{:.3}:{:.3}:{:.3}:{:.6}:{:.4}",
        plan.outgoing_video_id,
        plan.incoming_video_id,
        plan.mix_start,
        plan.incoming_cue,
        plan.blend_duration,
        plan.tempo_ratio,
        plan.vocal_overlap
    );
    let digest = Sha256::digest(identity.as_bytes());
    digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stem_cache_directory() -> Option<PathBuf> {
    dirs::cache_dir().map(|directory| directory.join("ytui").join("stems"))
}

/// Drops stale or surplus prepared clips so the cache stays bounded across
/// restarts. Failures are ignored: a clip that cannot be removed is simply
/// retried on the next run.
fn prune_stem_cache(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let now = SystemTime::now();
    let mut clips = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok());
        match path.extension().and_then(|value| value.to_str()) {
            Some("wav") => {
                if age.is_some_and(|age| age > STEM_CACHE_MAX_AGE) {
                    let _ = fs::remove_file(&path);
                } else {
                    clips.push((age, path));
                }
            }
            Some("part") if age.is_some_and(|age| age > STEM_CACHE_STALE_PART_AGE) => {
                let _ = fs::remove_file(&path);
            }
            _ => {}
        }
    }
    // Newest first so trimming the surplus removes the oldest clips.
    clips.sort_by_key(|(age, _)| *age);
    for (_, path) in clips.into_iter().skip(STEM_CACHE_MAX_FILES) {
        let _ = fs::remove_file(path);
    }
}

fn temp_wav_path() -> PathBuf {
    let id = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ytui-stem-{}-{id}.wav", std::process::id()))
}

fn valid_stem_file(path: &Path) -> bool {
    hound::WavReader::open(path).is_ok_and(|reader| {
        let spec = reader.spec();
        spec.channels == 2
            && spec.sample_rate == SAMPLE_RATE
            && spec.bits_per_sample == 16
            && reader.duration() >= SAMPLE_RATE
    })
}

fn model_directory() -> Option<PathBuf> {
    dirs::cache_dir().map(|directory| directory.join("ytui").join("models"))
}

fn ensure_model() -> Result<PathBuf, String> {
    let directory =
        model_directory().ok_or_else(|| "no cache directory for the stem model".to_owned())?;
    fs::create_dir_all(&directory)
        .map_err(|error| format!("could not create the model directory: {error}"))?;
    let path = directory.join(MODEL_FILENAME);
    if matches_checksum(&path) {
        return Ok(path);
    }
    download_model(&path)?;
    if !matches_checksum(&path) {
        let _ = fs::remove_file(&path);
        return Err("the downloaded stem model failed its checksum".to_owned());
    }
    Ok(path)
}

fn matches_checksum(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        == MODEL_SHA256
}

fn download_model(path: &Path) -> Result<(), String> {
    let partial = path.with_extension("onnx.part");
    let client = reqwest::blocking::Client::builder()
        .timeout(MODEL_TIMEOUT)
        .build()
        .map_err(|error| format!("could not create the stem model downloader: {error}"))?;
    let mut response = client
        .get(MODEL_URL)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("could not download the stem model: {error}"))?;
    let mut file = fs::File::create(&partial)
        .map_err(|error| format!("could not write the stem model: {error}"))?;
    io::copy(&mut response, &mut file)
        .map_err(|error| format!("could not save the stem model: {error}"))?;
    file.flush()
        .map_err(|error| format!("could not save the stem model: {error}"))?;
    fs::rename(&partial, path).map_err(|error| format!("could not install the stem model: {error}"))
}

fn supports_prebuilt_ort() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_matches_numpy_edges() {
        assert_eq!(reflect(-1, 10), 1);
        assert_eq!(reflect(10, 10), 8);
        assert_eq!(reflect(14, 10), 4);
    }

    #[test]
    fn vocal_gain_tracks_the_clash_fraction() {
        let mut plan = test_plan();
        plan.vocal_overlap = 0.0;
        assert_eq!(vocal_gain(&plan), 1.0);
        plan.vocal_overlap = 1.0;
        assert_eq!(vocal_gain(&plan), 0.0);
        plan.vocal_overlap = 0.25;
        assert!((vocal_gain(&plan) - 0.75).abs() < f32::EPSILON);
    }

    #[test]
    fn transition_mix_interpolates_between_mixture_and_instrumental() {
        let mixture = 0.5;
        let instrumental = 0.25;
        assert!((transition_sample(mixture, instrumental, 1.0) - mixture).abs() < 1e-6);
        assert!(
            (transition_sample(mixture, instrumental, 0.0) - instrumental * COMPENSATION).abs()
                < 1e-6
        );
    }

    #[test]
    fn transition_keys_include_timing() {
        let mut plan = test_plan();
        let first = transition_key(&plan);
        plan.incoming_cue += 1.0;
        assert_ne!(first, transition_key(&plan));
    }

    #[test]
    fn matches_plan_requires_identical_timing_and_clash() {
        let plan = test_plan();
        let stem = StemTransition {
            outgoing_video_id: plan.outgoing_video_id.clone(),
            incoming_video_id: plan.incoming_video_id.clone(),
            path: PathBuf::from("missing.wav"),
            mix_start: plan.mix_start,
            incoming_cue: plan.incoming_cue,
            blend_duration: plan.blend_duration,
            tempo_ratio: plan.tempo_ratio,
            vocal_overlap: plan.vocal_overlap,
        };
        assert!(stem.matches_plan(&plan));

        let mut shifted = plan.clone();
        shifted.mix_start += 0.5;
        assert!(!stem.matches_plan(&shifted));

        let mut quieter = plan.clone();
        quieter.vocal_overlap = (plan.vocal_overlap - 0.1).max(0.0);
        assert!(!stem.matches_plan(&quieter));
    }

    #[test]
    fn preparation_timeout_stays_within_bounds() {
        assert_eq!(preparation_timeout(0.1), Duration::from_secs(90));
        assert_eq!(preparation_timeout(1000.0), Duration::from_secs(600));
    }

    #[test]
    fn pcm_conversion_saturates_instead_of_wrapping() {
        assert_eq!(float_to_pcm(2.0), i16::MAX);
        assert_eq!(float_to_pcm(-2.0), i16::MIN);
        assert_eq!(float_to_pcm(0.0), 0);
    }

    /// Manual end-to-end check against a real clip. Run with a local stereo
    /// 44.1 kHz WAV:
    /// `YTUI_STEM_MANUAL_INPUT=/path/clip.wav cargo test renders_a_real_transition_clip -- --ignored --nocapture`
    #[test]
    #[ignore = "manual end-to-end MDX rendering check; needs a local clip and model"]
    fn renders_a_real_transition_clip() {
        let Ok(input) = std::env::var("YTUI_STEM_MANUAL_INPUT") else {
            eprintln!("set YTUI_STEM_MANUAL_INPUT to a stereo 44.1 kHz WAV");
            return;
        };
        let mut plan = test_plan();
        plan.mix_start = 0.0;
        plan.incoming_cue = 0.0;
        plan.blend_duration = 8.0;
        plan.tempo_ratio = 1.0;
        plan.vocal_overlap = 1.0;
        let stem = prepare_transition(&input, &plan).expect("prepare transition");
        assert!(valid_stem_file(&stem.path), "output clip was not valid");
        eprintln!("rendered {}", stem.path.display());
    }

    fn test_plan() -> MixPlan {
        MixPlan {
            outgoing_video_id: "out".to_owned(),
            incoming_video_id: "in".to_owned(),
            outgoing_bpm: 120.0,
            incoming_bpm: 120.0,
            tempo_ratio: 1.0,
            tempo_match_mode: crate::mix::TempoMatchMode::Normal,
            mix_start: 100.0,
            incoming_cue: 4.0,
            blend_duration: 16.0,
            bars: 8,
            kind: crate::mix::MixKind::Beatmatched,
            vocal_overlap: 1.0,
            bass_swap_fraction: 0.7,
            overlap_beats: 32,
        }
    }
}
