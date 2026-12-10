//! Speech audio front-end before Whisper recognition: 85 Hz high-pass filter, RNNoise neural
//! noise cancellation (`nnnoiseless`) with consonant-preserving wet/dry blend, neural VAD
//! silence trimming, and automatic gain control with soft limiting.

use nnnoiseless::DenoiseState;

/// Cleans 16 kHz mono normalized `f32` microphone audio in place before STT recognition, trimming
/// leading/trailing non-speech so Whisper does not hallucinate on silence.
pub(crate) fn clean_for_stt(samples: &mut Vec<f32>) {
    if samples.is_empty() {
        return;
    }
    high_pass_85hz(samples);
    let vad = denoise_rnnoise(samples);
    trim_silence(samples, &vad);
    if !samples.is_empty() {
        auto_gain(samples);
    }
}

/// First-order high-pass filter at ~85 Hz (`fs = 16 kHz`) to remove DC offset and low rumble.
fn high_pass_85hz(samples: &mut [f32]) {
    // alpha = RC / (RC + dt) with fc = 85 Hz, fs = 16000 Hz.
    const ALPHA: f32 = 0.9677;
    let mut prev_x = *samples.first().unwrap_or(&0.0);
    let mut prev_y = 0.0f32;
    for sample in samples {
        let x = *sample;
        let y = ALPHA * (prev_y + x - prev_x);
        *sample = y;
        prev_x = x;
        prev_y = y;
    }
}

/// Runs Xiph RNNoise (`nnnoiseless`) at its native 48 kHz via 3x upsample/downsample, blends
/// 80% denoised / 20% dry to preserve crisp voiceless consonants, and returns per-10ms VAD
/// speech probabilities (`0.0..=1.0`).
fn denoise_rnnoise(samples: &mut [f32]) -> Vec<f32> {
    const SCALE: f32 = 32_768.0;
    const WET: f32 = 0.80;
    const DRY: f32 = 1.0 - WET;

    let n = samples.len();
    let mut up48 = Vec::with_capacity(n * 3);
    for i in 0..n {
        let cur = *samples.get(i).unwrap_or(&0.0) * SCALE;
        let next = *samples.get(i + 1).unwrap_or(&(cur / SCALE)) * SCALE;
        up48.push(cur);
        up48.push(cur + (next - cur) * (1.0 / 3.0));
        up48.push(cur + (next - cur) * (2.0 / 3.0));
    }

    let mut denoiser = DenoiseState::new();
    let frame_size = DenoiseState::FRAME_SIZE;
    let mut in_frame = [0.0f32; DenoiseState::FRAME_SIZE];
    let mut out_frame = [0.0f32; DenoiseState::FRAME_SIZE];
    let mut clean48 = Vec::with_capacity(up48.len());
    let mut vad_frames = Vec::with_capacity(up48.len() / frame_size + 1);

    let mut offset = 0usize;
    while offset < up48.len() {
        let end = (offset + frame_size).min(up48.len());
        let chunk = up48.get(offset..end).unwrap_or(&[]);
        in_frame.fill(0.0);
        if let Some(dst) = in_frame.get_mut(..chunk.len()) {
            dst.copy_from_slice(chunk);
        }
        let vad = denoiser.process_frame(&mut out_frame, &in_frame);
        vad_frames.push(vad);
        if let Some(valid) = out_frame.get(..chunk.len()) {
            clean48.extend_from_slice(valid);
        }
        offset += frame_size;
    }

    // 3-point boxcar downsample back to 16 kHz, blending 80% denoised + 20% dry.
    for (i, sample) in samples.iter_mut().enumerate() {
        let base = i * 3;
        let s0 = *clean48.get(base).unwrap_or(&0.0);
        let s1 = *clean48.get(base + 1).unwrap_or(&s0);
        let s2 = *clean48.get(base + 2).unwrap_or(&s1);
        let denoised = (s0 + s1 + s2) / (3.0 * SCALE);
        *sample = (WET * denoised + DRY * *sample).clamp(-1.0, 1.0);
    }

    vad_frames
}

/// Trims leading and trailing non-speech using RNNoise's per-10ms VAD probabilities. Clears
/// `samples` if fewer than 6 speech frames (~60 ms) are detected so Whisper skips pure silence.
fn trim_silence(samples: &mut Vec<f32>, vad_frames: &[f32]) {
    const SAMPLES_PER_10MS: usize = 160;
    const VAD_THRESHOLD: f32 = 0.35;
    const MIN_SPEECH_FRAMES: usize = 6;
    const PAD_FRAMES: usize = 16; // 160 ms padding before and after speech

    let speech_count = vad_frames.iter().filter(|&&p| p >= VAD_THRESHOLD).count();
    if speech_count < MIN_SPEECH_FRAMES {
        samples.clear();
        return;
    }

    let first = vad_frames
        .iter()
        .position(|&p| p >= VAD_THRESHOLD)
        .unwrap_or(0);
    let last = vad_frames
        .iter()
        .rposition(|&p| p >= VAD_THRESHOLD)
        .unwrap_or(vad_frames.len().saturating_sub(1));

    let start_sample = first.saturating_sub(PAD_FRAMES) * SAMPLES_PER_10MS;
    let end_sample = ((last + 1 + PAD_FRAMES) * SAMPLES_PER_10MS).min(samples.len());
    if start_sample < end_sample {
        let trimmed = samples
            .get(start_sample..end_sample)
            .unwrap_or(&[])
            .to_vec();
        *samples = trimmed;
    }
}

/// Normalizes active speech frames to a consistent target RMS (~-18 dBFS) with a `tanh` limiter
/// while leaving pure silence unamplified.
fn auto_gain(samples: &mut [f32]) {
    const FRAME_SAMPLES: usize = 320; // 20 ms at 16 kHz
    const SPEECH_FLOOR_RMS: f32 = 0.005; // ~-46 dBFS after denoising
    const TARGET_RMS: f32 = 0.12; // ~-18.4 dBFS
    const MAX_GAIN: f32 = 16.0; // +24 dB cap
    const MIN_GAIN: f32 = 0.25; // -12 dB cap

    let mut active_rms = Vec::new();
    for frame in samples.chunks(FRAME_SAMPLES) {
        let count = u16::try_from(frame.len()).map_or(1.0, f32::from);
        let energy: f32 = frame.iter().map(|&s| s * s).sum();
        let rms = (energy / count).sqrt();
        if rms >= SPEECH_FLOOR_RMS {
            active_rms.push(rms);
        }
    }

    if active_rms.is_empty() {
        return;
    }
    active_rms.sort_by(f32::total_cmp);
    // 75th percentile active speech RMS avoids both quiet pauses and single-frame spikes.
    let idx = (active_rms.len() * 3) / 4;
    let ref_rms = *active_rms
        .get(idx.min(active_rms.len().saturating_sub(1)))
        .unwrap_or(&TARGET_RMS);
    let gain = (TARGET_RMS / ref_rms.max(1e-6)).clamp(MIN_GAIN, MAX_GAIN);

    for sample in samples {
        *sample = (*sample * gain).tanh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_pass_removes_dc_offset() {
        let mut buf = vec![0.4f32; 1600];
        high_pass_85hz(&mut buf);
        let tail = buf.get(1200..).unwrap_or(&[]);
        assert!(tail.iter().all(|&s| s.abs() < 0.01));
    }

    #[test]
    fn trim_silence_clears_when_no_speech() {
        let mut samples = vec![0.01f32; 1600];
        let vad = vec![0.05f32; 10];
        trim_silence(&mut samples, &vad);
        assert!(samples.is_empty());
    }

    #[test]
    fn auto_gain_boosts_quiet_speech_and_keeps_silence_quiet() {
        let mut quiet_speech: Vec<f32> = (0..1600)
            .map(|i| 0.01 * (u16::try_from(i).map_or(0.0, f32::from) * 0.2).sin())
            .collect();
        auto_gain(&mut quiet_speech);
        let peak = quiet_speech.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            peak > 0.1,
            "quiet speech should be boosted, got peak={peak}"
        );

        let mut silence = vec![0.0001f32; 1600];
        auto_gain(&mut silence);
        assert!(silence.iter().all(|&s| s.abs() < 0.001));
    }
}
