//! Vocal-presence analysis using the Open-Unmix UMX-HQ magnitude model.
//!
//! The model predicts a magnitude spectrogram for the vocal stem. Dividing that
//! prediction by the mixture magnitude gives a per-bin mask; averaging the mask
//! over the vocal band and both channels yields a compact "is someone singing
//! here" curve. That curve is what the Automix planner uses to tell whether a
//! transition would overlap two lead vocals.
//!
//! The int8 export is the one distributed with BitChord, which in turn comes
//! from the Open-Unmix project. Its input is the unnormalised magnitude STFT
//! with a periodic Hann window, 4096-point FFT, 1024-hop, 2049 bins, laid out
//! as `[batch, channel, bin, frame]` in 960-frame chunks.

use rustfft::{FftPlanner, num_complex::Complex};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

pub const VOCAL_ACTIVE_THRESHOLD: f32 = 0.6;

const SAMPLE_RATE: usize = 44_100;
const FFT_SIZE: usize = 4096;
const HOP_SIZE: usize = 1024;
const BIN_COUNT: usize = FFT_SIZE / 2 + 1;
const CHUNK_FRAMES: usize = 960;
const VOCAL_LOW_BIN: usize = 18; // floor(200 * 4096 / 44100)
const VOCAL_HIGH_BIN: usize = 373; // ceil(4000 * 4096 / 44100), exclusive
const MAGNITUDE_FLOOR: f32 = 1e-6;

const MODEL_FILENAME: &str = "vocals_umxhq_int8.onnx";
const MODEL_URL: &str = "https://raw.githubusercontent.com/nmovie20201/BitChord/main/app/src/main/assets/vocals_umxhq_int8.onnx";
const MODEL_SHA256: &str = "a2be987b55a29bc149d3a6ae99b08175d81f85ee292a8ea21f96c3a473bc94cb";
const MODEL_TIMEOUT: Duration = Duration::from_secs(180);

/// One vocal-presence value per STFT frame.
pub struct VocalCurve {
    pub values: Vec<f32>,
    pub hop_seconds: f64,
}

/// Measures vocal presence on interleaved PCM at 44.1 kHz.
///
/// Any failure (no network on first use, no ONNX runtime, unsupported model) is
/// reported to the caller, which then simply plans without vocal awareness.
pub fn analyze(samples: &[i16], channels: usize) -> Result<VocalCurve, String> {
    if channels == 0 {
        return Err("audio has no channels".to_owned());
    }
    let model = model().ok_or_else(|| "vocal model is unavailable".to_owned())?;
    let frames = samples.len() / channels;
    if frames < SAMPLE_RATE {
        return Err("track is too short for vocal analysis".to_owned());
    }

    let mut values = Vec::with_capacity(frames / HOP_SIZE + 1);
    let mut window = vec![0.0_f32; FFT_SIZE];
    for (index, sample) in window.iter_mut().enumerate() {
        *sample = 0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / FFT_SIZE as f32).cos();
    }
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);
    let mut frame = vec![Complex::new(0.0_f32, 0.0); FFT_SIZE];

    let total_frames = frames / HOP_SIZE + 1;
    let mut chunk = vec![0.0_f32; 2 * BIN_COUNT * CHUNK_FRAMES];
    let mut chunk_start = 0;
    while chunk_start < total_frames {
        let usable = CHUNK_FRAMES.min(total_frames - chunk_start);
        chunk.fill(0.0);
        for offset in 0..usable {
            let frame_index = chunk_start + offset;
            for channel in 0..2 {
                let source_channel = channel.min(channels - 1);
                for (index, slot) in frame.iter_mut().enumerate() {
                    let position = frame_index * HOP_SIZE + index;
                    let reflected =
                        reflect(position as isize - (FFT_SIZE / 2) as isize, frames as isize);
                    let sample =
                        f32::from(samples[reflected * channels + source_channel]) / 32768.0;
                    *slot = Complex::new(sample * window[index], 0.0);
                }
                fft.process(&mut frame);
                for bin in 0..BIN_COUNT {
                    chunk[(channel * BIN_COUNT + bin) * CHUNK_FRAMES + offset] = frame[bin].norm();
                }
            }
        }

        let mut session = model
            .session
            .lock()
            .map_err(|_| "vocal model lock was poisoned".to_owned())?;
        let tensor = ort::value::TensorRef::from_array_view((
            [1_usize, 2, BIN_COUNT, CHUNK_FRAMES],
            chunk.as_slice(),
        ))
        .map_err(|error| format!("could not build the vocal model input: {error}"))?;
        let outputs = session
            .run(ort::inputs!["mix_magnitude" => tensor])
            .map_err(|error| format!("vocal model inference failed: {error}"))?;
        let (_, target) = outputs["target_magnitude"]
            .try_extract_tensor::<f32>()
            .map_err(|error| format!("could not read the vocal model output: {error}"))?;
        if target.len() != chunk.len() {
            return Err("vocal model returned an unexpected tensor size".to_owned());
        }

        for offset in 0..usable {
            let mut sum = 0.0_f32;
            let mut count = 0_usize;
            for channel in 0..2 {
                for bin in VOCAL_LOW_BIN..VOCAL_HIGH_BIN {
                    let index = (channel * BIN_COUNT + bin) * CHUNK_FRAMES + offset;
                    let mixture = chunk[index];
                    if mixture <= MAGNITUDE_FLOOR {
                        continue;
                    }
                    let ratio = target[index] / mixture;
                    if ratio.is_finite() {
                        sum += ratio.clamp(0.0, 1.0);
                        count += 1;
                    }
                }
            }
            values.push(if count == 0 {
                0.0
            } else {
                (sum / count as f32).clamp(0.0, 1.0)
            });
        }

        chunk_start += usable;
    }

    Ok(VocalCurve {
        values,
        hop_seconds: HOP_SIZE as f64 / SAMPLE_RATE as f64,
    })
}

/// Reflects an index across the signal edges, matching NumPy's `reflect` mode.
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

struct VocalModel {
    // ONNX Runtime allows only one environment per process; keep it alive with
    // the session that was built from it.
    _environment: ort::environment::Environment,
    session: Mutex<ort::session::Session>,
}

struct VocalState {
    attempted: bool,
    model: Option<Arc<VocalModel>>,
}

static VOCAL_STATE: OnceLock<Mutex<VocalState>> = OnceLock::new();

fn model() -> Option<Arc<VocalModel>> {
    let state = VOCAL_STATE.get_or_init(|| {
        Mutex::new(VocalState {
            attempted: false,
            model: None,
        })
    });
    let mut state = state.lock().ok()?;
    if !state.attempted {
        state.attempted = true;
        state.model = VocalModel::load().ok().map(Arc::new);
    }
    state.model.clone()
}

impl VocalModel {
    fn load() -> Result<Self, String> {
        if !supports_prebuilt_ort() {
            return Err(
                "vocal analysis is unavailable: the bundled ONNX Runtime requires AVX2".to_owned(),
            );
        }
        let path = ensure_model()?;
        let environment = ort::init()
            .build()
            .map_err(|error| format!("could not start ONNX Runtime: {error}"))?;
        let session = ort::session::Session::builder(&environment)
            .map_err(|error| format!("could not configure ONNX Runtime: {error}"))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|error| format!("could not configure ONNX Runtime: {error}"))?
            .with_intra_threads(4)
            .map_err(|error| format!("could not configure ONNX Runtime: {error}"))?
            .commit_from_file(&path)
            .map_err(|error| format!("could not load the vocal model: {error}"))?;
        Ok(Self {
            _environment: environment,
            session: Mutex::new(session),
        })
    }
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

fn model_directory() -> Option<PathBuf> {
    dirs::cache_dir().map(|directory| directory.join("ytui").join("models"))
}

fn ensure_model() -> Result<PathBuf, String> {
    let directory =
        model_directory().ok_or_else(|| "no cache directory for the vocal model".to_owned())?;
    fs::create_dir_all(&directory)
        .map_err(|error| format!("could not create the model directory: {error}"))?;
    let path = directory.join(MODEL_FILENAME);
    if matches_checksum(&path) {
        return Ok(path);
    }
    download_model(&path)?;
    if !matches_checksum(&path) {
        let _ = fs::remove_file(&path);
        return Err("the downloaded vocal model failed its checksum".to_owned());
    }
    Ok(path)
}

fn matches_checksum(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let digest = Sha256::digest(&bytes);
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        == MODEL_SHA256
}

fn download_model(path: &Path) -> Result<(), String> {
    let destination = path.to_owned();
    let partial = destination.with_extension("onnx.part");
    let write_path = partial.clone();
    // The blocking client creates its own runtime, so run it on a dedicated
    // thread instead of inside Tokio's blocking pool.
    let handle = std::thread::spawn(move || -> Result<(), String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(MODEL_TIMEOUT)
            .build()
            .map_err(|error| format!("could not create the model downloader: {error}"))?;
        let mut response = client
            .get(MODEL_URL)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|error| format!("could not download the vocal model: {error}"))?;
        let mut file = fs::File::create(&write_path)
            .map_err(|error| format!("could not write the vocal model: {error}"))?;
        io::copy(&mut response, &mut file)
            .map_err(|error| format!("could not save the vocal model: {error}"))?;
        file.flush()
            .map_err(|error| format!("could not save the vocal model: {error}"))
    });
    handle
        .join()
        .map_err(|_| "the vocal model downloader panicked".to_owned())??;
    fs::rename(&partial, path)
        .map_err(|error| format!("could not install the vocal model: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_matches_the_padded_edges() {
        assert_eq!(reflect(-1, 10), 1);
        assert_eq!(reflect(-5, 10), 5);
        assert_eq!(reflect(0, 10), 0);
        assert_eq!(reflect(9, 10), 9);
        assert_eq!(reflect(10, 10), 8);
        assert_eq!(reflect(14, 10), 4);
    }

    #[test]
    fn vocal_band_covers_the_model_range() {
        let rate = SAMPLE_RATE as f64 / FFT_SIZE as f64;
        let low = VOCAL_LOW_BIN as f64 * rate;
        let high = (VOCAL_HIGH_BIN - 1) as f64 * rate;
        assert!(low <= 200.0 && low > 190.0);
        assert!((4000.0..4020.0).contains(&high));
    }

    #[test]
    #[ignore = "loads the live ONNX model and is run under an emulated legacy CPU"]
    fn prebuilt_runtime_respects_cpu_support() {
        let result = VocalModel::load();
        if supports_prebuilt_ort() {
            assert!(result.is_ok(), "AVX2 runtime should load");
        } else {
            assert_eq!(
                result.err().as_deref(),
                Some("vocal analysis is unavailable: the bundled ONNX Runtime requires AVX2"),
                "non-AVX2 CPU must skip ONNX Runtime"
            );
        }
    }
}
