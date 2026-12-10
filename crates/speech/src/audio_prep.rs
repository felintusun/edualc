//! Speech audio front-end before Whisper recognition: optional 48 kHz dual-mic center-focus
//! spatial filter (STFT mid/side coherence mask for laptop stereo arrays), 85 Hz high-pass filter,
//! native 48 kHz RNNoise neural noise cancellation (`nnnoiseless`) with consonant-preserving
//! wet/dry blend, neural VAD silence trimming, and automatic gain control with soft limiting.

use std::f32::consts::PI;

use nnnoiseless::DenoiseState;

/// Cleans 16 kHz mono normalized `f32` microphone audio in place before STT recognition, trimming
/// leading/trailing non-speech so Whisper does not hallucinate on silence.
pub(crate) fn clean_for_stt(samples: &mut Vec<f32>) {
    if samples.is_empty() {
        return;
    }
    high_pass_85hz(samples, 0.9677);
    let vad = denoise_rnnoise_16k(samples);
    trim_silence(samples, &vad);
    if !samples.is_empty() {
        auto_gain(samples);
    }
}

/// First-order high-pass coefficient for ~85 Hz at 48 kHz (`RC / (RC + dt)`).
const HP_ALPHA_48K: f32 = 0.9890;

/// Cleans 48 kHz stereo normalized `f32` microphone audio (such as a laptop's built-in dual-mic
/// array), applies a center-focus spatial filter to attenuate off-axis chatter and room noise,
/// runs RNNoise at its native 48 kHz, downsamples 3:1 to 16 kHz, trims silence, and normalizes
/// gain for Whisper.
pub(crate) fn clean_stereo_48k_for_stt(left: &mut [f32], right: &mut [f32]) -> Vec<f32> {
    let n = left.len().min(right.len());
    if n == 0 {
        return Vec::new();
    }
    let left = left.get_mut(..n).unwrap_or(&mut []);
    let right = right.get_mut(..n).unwrap_or(&mut []);

    high_pass_85hz(left, HP_ALPHA_48K);
    high_pass_85hz(right, HP_ALPHA_48K);

    let mut mono48 = center_focus_stereo_48k(left, right);
    let vad = denoise_rnnoise_48k(&mut mono48);
    let mut samples16 = downsample_48k_to_16k(&mono48);
    trim_silence(&mut samples16, &vad);
    if !samples16.is_empty() {
        auto_gain(&mut samples16);
    }
    samples16
}

/// Cleans 48 kHz mono normalized `f32` microphone audio at RNNoise's native 48 kHz, then
/// downsamples 3:1 to 16 kHz, trims silence, and normalizes gain for Whisper.
pub(crate) fn clean_mono_48k_for_stt(samples48: &mut [f32]) -> Vec<f32> {
    if samples48.is_empty() {
        return Vec::new();
    }
    high_pass_85hz(samples48, HP_ALPHA_48K);
    let vad = denoise_rnnoise_48k(samples48);
    let mut samples16 = downsample_48k_to_16k(samples48);
    trim_silence(&mut samples16, &vad);
    if !samples16.is_empty() {
        auto_gain(&mut samples16);
    }
    samples16
}

/// First-order high-pass filter at ~85 Hz to remove hardware DC offset and low rumble.
fn high_pass_85hz(samples: &mut [f32], alpha: f32) {
    let mut prev_x = *samples.first().unwrap_or(&0.0);
    let mut prev_y = 0.0f32;
    for sample in samples {
        let x = *sample;
        let y = alpha * (prev_y + x - prev_x);
        *sample = y;
        prev_x = x;
        prev_y = y;
    }
}

/// Attenuates off-axis sound (side chatter, ambient room noise) on a 48 kHz dual-mic stereo pair
/// using an STFT mid/side coherence mask while preserving dead-center speech (`L ≈ R`).
/// Automatically bypasses when the input is a mono-duplicated source (e.g. a single-mic headset).
fn center_focus_stereo_48k(left: &[f32], right: &[f32]) -> Vec<f32> {
    const N_FFT: usize = 512;
    const HOP: usize = 256;
    // Below ~280 Hz (bin 3 at 48 kHz / 512 = 93.75 Hz/bin), wavelengths exceed ~1.2 m so a
    // 4-6 cm laptop mic array has negligible phase separation; leave those bins unattenuated.
    const MIN_SPATIAL_BIN: usize = 3;
    const GAIN_FLOOR: f32 = 0.20;

    let n = left.len().min(right.len());
    if n < N_FFT {
        return left
            .iter()
            .zip(right.iter())
            .map(|(&l, &r)| 0.5 * (l + r))
            .collect();
    }

    // Detect mono-duplicated stereo (e.g. Bluetooth headset or mono USB mic upmixed by PipeWire)
    // so we don't spend time or alter single-capsule audio.
    let mut mid_energy = 0.0f64;
    let mut side_energy = 0.0f64;
    for (&l, &r) in left.iter().zip(right.iter()) {
        let m = f64::from(0.5 * (l + r));
        let s = f64::from(0.5 * (l - r));
        mid_energy += m * m;
        side_energy += s * s;
    }
    if side_energy <= mid_energy * 0.0004 {
        return left
            .iter()
            .zip(right.iter())
            .map(|(&l, &r)| 0.5 * (l + r))
            .collect();
    }

    let window = hann_window(N_FFT);
    let mut out = vec![0.0f32; n];
    let mut weight = vec![0.0f32; n];
    let mut buf_l = [(0.0f32, 0.0f32); N_FFT];
    let mut buf_r = [(0.0f32, 0.0f32); N_FFT];
    let mut buf_m = [(0.0f32, 0.0f32); N_FFT];

    let mut pos = 0usize;
    while pos < n {
        for i in 0..N_FFT {
            let w = *window.get(i).unwrap_or(&0.0);
            let l = *left.get(pos + i).unwrap_or(&0.0) * w;
            let r = *right.get(pos + i).unwrap_or(&0.0) * w;
            if let Some(slot) = buf_l.get_mut(i) {
                *slot = (l, 0.0);
            }
            if let Some(slot) = buf_r.get_mut(i) {
                *slot = (r, 0.0);
            }
        }

        fft_radix2(&mut buf_l, false);
        fft_radix2(&mut buf_r, false);

        for k in 0..=N_FFT / 2 {
            let (lr, li) = *buf_l.get(k).unwrap_or(&(0.0, 0.0));
            let (rr, ri) = *buf_r.get(k).unwrap_or(&(0.0, 0.0));
            let mr = 0.5 * (lr + rr);
            let mi = 0.5 * (li + ri);
            let sr = 0.5 * (lr - rr);
            let si = 0.5 * (li - ri);

            let gain = if k < MIN_SPATIAL_BIN {
                1.0
            } else {
                let pm = mr * mr + mi * mi;
                let ps = sr * sr + si * si;
                // Center coherence: 1.0 for dead-center in-phase voice, ~0.5 for diffuse noise,
                // < 0.5 for off-axis side chatter.
                let coherence = pm / (pm + ps + 1e-12);
                ((coherence - 0.45) / 0.45).clamp(GAIN_FLOOR, 1.0)
            };

            let out_bin = (mr * gain, mi * gain);
            if let Some(slot) = buf_m.get_mut(k) {
                *slot = out_bin;
            }
            if k > 0 && k < N_FFT / 2 {
                // Hermitian symmetry for real-valued inverse FFT.
                if let Some(slot) = buf_m.get_mut(N_FFT - k) {
                    *slot = (out_bin.0, -out_bin.1);
                }
            }
        }

        fft_radix2(&mut buf_m, true);

        for i in 0..N_FFT {
            let idx = pos + i;
            if idx >= n {
                break;
            }
            let w = *window.get(i).unwrap_or(&0.0);
            let val = buf_m.get(i).map_or(0.0, |c| c.0) * w;
            if let Some(dst) = out.get_mut(idx) {
                *dst += val;
            }
            if let Some(wt) = weight.get_mut(idx) {
                *wt += w * w;
            }
        }

        pos += HOP;
    }

    for (sample, &wt) in out.iter_mut().zip(weight.iter()) {
        if wt > 1e-6 {
            *sample /= wt;
        }
    }
    out
}

fn hann_window(len: usize) -> Vec<f32> {
    let denom = u16::try_from(len).map_or(1.0, f32::from);
    (0..len)
        .map(|i| {
            let x = u16::try_from(i).map_or(0.0, f32::from);
            0.5 * (1.0 - (2.0 * PI * x / denom).cos())
        })
        .collect()
}

/// In-place iterative radix-2 Cooley-Tukey FFT on a power-of-two slice of `(re, im)` pairs.
fn fft_radix2(buf: &mut [(f32, f32)], inverse: bool) {
    let n = buf.len();
    debug_assert!(n.is_power_of_two());

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            buf.swap(i, j);
        }
    }

    let sign = if inverse { 1.0f32 } else { -1.0f32 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = sign * 2.0 * PI / u16::try_from(len).map_or(1.0, f32::from);
        let (wlen_sin, wlen_cos) = angle.sin_cos();
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..half {
                let u = *buf.get(start + k).unwrap_or(&(0.0, 0.0));
                let v = *buf.get(start + k + half).unwrap_or(&(0.0, 0.0));
                let tr = v.0 * wr - v.1 * wi;
                let ti = v.0 * wi + v.1 * wr;
                if let Some(slot) = buf.get_mut(start + k) {
                    *slot = (u.0 + tr, u.1 + ti);
                }
                if let Some(slot) = buf.get_mut(start + k + half) {
                    *slot = (u.0 - tr, u.1 - ti);
                }
                let next_wr = wr * wlen_cos - wi * wlen_sin;
                let next_wi = wr * wlen_sin + wi * wlen_cos;
                wr = next_wr;
                wi = next_wi;
            }
            start += len;
        }
        len <<= 1;
    }

    if inverse {
        let inv_n = 1.0 / u16::try_from(n).map_or(1.0, f32::from);
        for c in buf {
            c.0 *= inv_n;
            c.1 *= inv_n;
        }
    }
}

/// Runs Xiph RNNoise (`nnnoiseless`) directly at its native 48 kHz in place, blending 80%
/// denoised / 20% dry to preserve crisp voiceless consonants, and returns per-10ms VAD speech
/// probabilities (`0.0..=1.0`).
fn denoise_rnnoise_48k(samples48: &mut [f32]) -> Vec<f32> {
    const SCALE: f32 = 32_768.0;
    const WET: f32 = 0.80;
    const DRY: f32 = 1.0 - WET;

    let mut denoiser = DenoiseState::new();
    let frame_size = DenoiseState::FRAME_SIZE;
    let mut in_frame = [0.0f32; DenoiseState::FRAME_SIZE];
    let mut out_frame = [0.0f32; DenoiseState::FRAME_SIZE];
    let mut vad_frames = Vec::with_capacity(samples48.len() / frame_size + 1);

    let mut offset = 0usize;
    while offset < samples48.len() {
        let end = (offset + frame_size).min(samples48.len());
        let chunk = samples48.get_mut(offset..end).unwrap_or(&mut []);
        in_frame.fill(0.0);
        for (dst, &src) in in_frame.iter_mut().zip(chunk.iter()) {
            *dst = src * SCALE;
        }
        let vad = denoiser.process_frame(&mut out_frame, &in_frame);
        vad_frames.push(vad);
        for (dst, &clean) in chunk.iter_mut().zip(out_frame.iter()) {
            let denoised = clean / SCALE;
            *dst = (WET * denoised + DRY * *dst).clamp(-1.0, 1.0);
        }
        offset += frame_size;
    }

    vad_frames
}

/// Anti-aliased 3:1 downsample from 48 kHz to 16 kHz using a symmetric 7-tap low-pass FIR kernel.
fn downsample_48k_to_16k(samples48: &[f32]) -> Vec<f32> {
    // Raised-cosine-windowed low-pass taps summing to 1.0, suppressing frequencies above ~7.5 kHz.
    const KERNEL: [f32; 7] = [0.03, 0.11, 0.22, 0.28, 0.22, 0.11, 0.03];
    let out_len = samples48.len() / 3;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let center = i * 3 + 1;
        let mut acc = 0.0f32;
        for (tap_idx, &w) in KERNEL.iter().enumerate() {
            let sample_idx = (center + tap_idx)
                .saturating_sub(3)
                .min(samples48.len() - 1);
            acc += *samples48.get(sample_idx).unwrap_or(&0.0) * w;
        }
        out.push(acc);
    }
    out
}

/// Runs Xiph RNNoise (`nnnoiseless`) on 16 kHz mono audio via 3x upsample/downsample, blends
/// 80% denoised / 20% dry to preserve crisp voiceless consonants, and returns per-10ms VAD
/// speech probabilities (`0.0..=1.0`).
fn denoise_rnnoise_16k(samples: &mut [f32]) -> Vec<f32> {
    let n = samples.len();
    let mut up48 = Vec::with_capacity(n * 3);
    for i in 0..n {
        let cur = *samples.get(i).unwrap_or(&0.0);
        let next = *samples.get(i + 1).unwrap_or(&cur);
        up48.push(cur);
        up48.push(cur + (next - cur) * (1.0 / 3.0));
        up48.push(cur + (next - cur) * (2.0 / 3.0));
    }

    let vad_frames = denoise_rnnoise_48k(&mut up48);

    for (i, sample) in samples.iter_mut().enumerate() {
        let base = i * 3;
        let s0 = *up48.get(base).unwrap_or(&0.0);
        let s1 = *up48.get(base + 1).unwrap_or(&s0);
        let s2 = *up48.get(base + 2).unwrap_or(&s1);
        *sample = ((s0 + s1 + s2) / 3.0).clamp(-1.0, 1.0);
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
        high_pass_85hz(&mut buf, 0.9677);
        let tail = buf.get(1200..).unwrap_or(&[]);
        assert!(tail.iter().all(|&s| s.abs() < 0.01));
    }

    #[test]
    fn center_focus_preserves_center_and_attenuates_side_chatter() {
        let n = 4096usize;
        // 1 kHz dead-center voice (`L == R`) + 2.5 kHz off-axis chatter (`L` delayed by 4 samples).
        let center: Vec<f32> = (0..n)
            .map(|i| {
                let t = u16::try_from(i).map_or(0.0, f32::from) / 48_000.0;
                0.5 * (2.0 * PI * 1000.0 * t).sin()
            })
            .collect();
        let side_l: Vec<f32> = (0..n)
            .map(|i| {
                let t = u16::try_from(i).map_or(0.0, f32::from) / 48_000.0;
                0.5 * (2.0 * PI * 2500.0 * t).sin()
            })
            .collect();
        let side_r: Vec<f32> = (0..n)
            .map(|i| {
                let t = u16::try_from(i.saturating_sub(4)).map_or(0.0, f32::from) / 48_000.0;
                0.5 * (2.0 * PI * 2500.0 * t).sin()
            })
            .collect();

        // Pure center (plus tiny side dither so mono-bypass does not trigger).
        let left_c: Vec<f32> = center
            .iter()
            .enumerate()
            .map(|(i, &c)| c + if i % 2 == 0 { 0.02 } else { -0.02 })
            .collect();
        let right_c: Vec<f32> = center
            .iter()
            .enumerate()
            .map(|(i, &c)| c - if i % 2 == 0 { 0.02 } else { -0.02 })
            .collect();
        let out_center = center_focus_stereo_48k(&left_c, &right_c);
        let rms_center = rms(out_center.get(512..n - 512).unwrap_or(&[]));

        // Pure off-axis side chatter (`L` and `R` out of phase at 2.5 kHz).
        let out_side = center_focus_stereo_48k(&side_l, &side_r);
        let rms_side = rms(out_side.get(512..n - 512).unwrap_or(&[]));

        assert!(
            rms_center > 0.30,
            "center voice should pass near unity, got rms={rms_center}"
        );
        assert!(
            rms_side < rms_center * 0.45,
            "off-axis chatter should be attenuated, center={rms_center} side={rms_side}"
        );
    }

    #[test]
    fn center_focus_bypasses_mono_duplicated_stereo() {
        let mono: Vec<f32> = (0..2048)
            .map(|i| 0.4 * (u16::try_from(i).map_or(0.0, f32::from) * 0.1).sin())
            .collect();
        let out = center_focus_stereo_48k(&mono, &mono);
        assert_eq!(out.len(), mono.len());
        let max_err = out
            .iter()
            .zip(mono.iter())
            .map(|(&a, &b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 1e-6, "mono bypass should be exact, err={max_err}");
    }

    fn rms(samples: &[f32]) -> f32 {
        let n = u16::try_from(samples.len()).map_or(1.0, f32::from);
        (samples.iter().map(|&s| s * s).sum::<f32>() / n).sqrt()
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
