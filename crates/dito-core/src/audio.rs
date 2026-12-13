/// Mono PCM at 16 kHz, the format every engine consumes.
pub const SAMPLE_RATE: u32 = 16_000;
/// Shorter than this, a clip cannot hold a word.
pub const MIN_CLIP_MS: u64 = 120;

/// Whole-clip levels at or above either of these count as speech on their own.
const SPEECH_RMS: f32 = 0.003;
const SPEECH_PEAK: f32 = 0.01;
/// A quieter clip whose peak stays below this is digital silence or the bare hardware floor.
const WHISPER_MIN_PEAK: f32 = 0.0025;
const FRAME_LEN: usize = SAMPLE_RATE as usize / 50;
/// A whispered frame clears this absolute level and stands this many times above the clip's own noise floor (about
/// 11 dB).
const WHISPER_FRAME_RMS: f32 = 0.0012;
const WHISPER_SNR: f32 = 3.5;
/// The noise floor is the frame level this share of frames stays under, counting only frames above `NOISE_FLOOR_MIN`:
/// digital zeros, such as a Bluetooth link's opening, are no floor a voice stands above.
const NOISE_FLOOR_PERCENTILE: usize = 20;
const NOISE_FLOOR_MIN: f32 = 1e-4;
/// 100 ms of contiguous 20 ms frames: a whispered syllable lasts this long, a key click does not.
const WHISPER_MIN_FRAMES: usize = 5;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioClip {
    pub samples: Vec<f32>,
    /// Samples the recorder dropped before `samples[0]`, such as a Bluetooth link's opening zeros.
    lead_trimmed: usize,
}

impl AudioClip {
    pub fn new(samples: Vec<f32>) -> Self {
        Self { samples, lead_trimmed: 0 }
    }

    pub fn silence(seconds: f32) -> Self {
        Self::new(vec![0.0; (SAMPLE_RATE as f32 * seconds) as usize])
    }

    pub fn with_lead_trimmed(mut self, samples: usize) -> Self {
        self.lead_trimmed = samples;
        self
    }

    pub fn lead_trimmed(&self) -> usize {
        self.lead_trimmed
    }

    /// Maps an offset counted in the live recording buffer, before any lead trim, to an index into `samples`. `None`
    /// when the offset falls in the trimmed lead or past the clip's end: the caller then works on the whole clip
    /// instead of slicing at a shifted index and losing speech (ADR-0003).
    pub fn live_to_trimmed_offset(&self, live_offset: usize) -> Option<usize> {
        live_offset.checked_sub(self.lead_trimmed).filter(|offset| *offset <= self.samples.len())
    }

    pub fn duration_ms(&self) -> u64 {
        self.samples.len() as u64 * 1000 / SAMPLE_RATE as u64
    }

    pub fn rms(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().map(|s| s * s).sum();
        (sum / self.samples.len() as f32).sqrt()
    }

    pub fn peak(&self) -> f32 {
        self.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    /// The 120ms floor keeps accidental key taps out while still admitting single-syllable words, which land at
    /// 150–300ms. A decent peak counts as speech even when lead-in silence dilutes the whole-clip RMS. Below those
    /// levels a clip still counts as speech when it holds a whisper ([`has_sustained_whisper`]), so a quiet voice is
    /// kept like a loud one (ADR-0003).
    pub fn is_effectively_silent(&self) -> bool {
        if self.duration_ms() < MIN_CLIP_MS {
            return true;
        }
        let peak = self.peak();
        if self.rms() >= SPEECH_RMS || peak >= SPEECH_PEAK {
            return false;
        }
        peak < WHISPER_MIN_PEAK || !has_sustained_whisper(&self.samples)
    }

    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = (self.samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in &self.samples {
            let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn from_wav(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return None;
        }
        let mut pos = 12;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
            if id == b"data" {
                let end = (pos + 8 + len).min(bytes.len());
                let samples = bytes[pos + 8..end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes(*c) as f32 / i16::MAX as f32)
                    .collect();
                return Some(Self::new(samples));
            }
            pos += 8 + len + (len & 1);
        }
        None
    }
}

/// Whether some stretch of `samples` stands clearly above the clip's own noise floor for as long as a whispered
/// syllable: a steady fan or room hiss never rises above its own floor, and a key click lasts a frame or two.
fn has_sustained_whisper(samples: &[f32]) -> bool {
    let frames: Vec<f32> = samples.as_chunks::<FRAME_LEN>().0.iter().map(|frame| ac_rms(frame)).collect();
    if frames.len() < WHISPER_MIN_FRAMES {
        return false;
    }
    let mut audible: Vec<f32> = frames.iter().copied().filter(|&rms| rms > NOISE_FLOOR_MIN).collect();
    if audible.is_empty() {
        return false;
    }
    let rank = (audible.len() - 1) * NOISE_FLOOR_PERCENTILE / 100;
    let floor = *audible.select_nth_unstable_by(rank, f32::total_cmp).1;
    let threshold = WHISPER_FRAME_RMS.max(floor * WHISPER_SNR);
    let mut run = 0;
    frames.iter().any(|&rms| {
        run = if rms >= threshold { run + 1 } else { 0 };
        run >= WHISPER_MIN_FRAMES
    })
}

/// RMS around the frame's own mean: a DC offset carries no sound.
fn ac_rms(frame: &[f32]) -> f32 {
    let n = frame.len() as f32;
    let mean = frame.iter().sum::<f32>() / n;
    (frame.iter().map(|s| (s - mean).powi(2)).sum::<f32>() / n).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip_keeps_length_and_shape() {
        let clip = AudioClip::new((0..1600).map(|i| (i as f32 / 50.0).sin() * 0.5).collect());
        let back = AudioClip::from_wav(&clip.to_wav()).unwrap();
        assert_eq!(back.samples.len(), clip.samples.len());
        assert!((back.samples[400] - clip.samples[400]).abs() < 1e-3);
    }

    #[test]
    fn a_new_clip_has_no_lead_trim() {
        let clip = AudioClip::new(vec![0.1; 100]);
        assert_eq!(clip.lead_trimmed(), 0);
        assert_eq!(clip.live_to_trimmed_offset(40), Some(40));
        assert_eq!(AudioClip::silence(0.01).lead_trimmed(), 0);
    }

    #[test]
    fn live_offsets_shift_by_the_lead_trim() {
        let clip = AudioClip::new(vec![0.1; 100]).with_lead_trimmed(30);
        assert_eq!(clip.lead_trimmed(), 30);
        assert_eq!(clip.live_to_trimmed_offset(75), Some(45));
        assert_eq!(clip.live_to_trimmed_offset(30), Some(0), "the first kept sample");
        assert_eq!(clip.live_to_trimmed_offset(130), Some(100), "the clip's end");
        assert_eq!(clip.live_to_trimmed_offset(29), None, "inside the trimmed lead");
        assert_eq!(clip.live_to_trimmed_offset(0), None);
        assert_eq!(clip.live_to_trimmed_offset(131), None, "past the clip's end");
    }

    #[test]
    fn silence_and_short_clips_are_flagged() {
        assert!(AudioClip::silence(1.0).is_effectively_silent());
        assert!(AudioClip::new(vec![0.5; 100]).is_effectively_silent());
        assert!(!AudioClip::new(vec![0.3; 16_000]).is_effectively_silent());
    }

    #[test]
    fn single_syllable_clips_are_not_flagged() {
        assert!(!AudioClip::new(vec![0.3; 3_200]).is_effectively_silent());
        // A short word wrapped in lead-in silence: low whole-clip RMS, healthy peak.
        let mut samples = vec![0.0f32; 2_400];
        samples.extend(vec![0.4; 1_600]);
        samples.extend(vec![0.0f32; 2_400]);
        assert!(!AudioClip::new(samples).is_effectively_silent());
        // Near-silence with the same shape stays rejected.
        let mut samples = vec![0.0f32; 2_400];
        samples.extend(vec![0.004; 1_600]);
        samples.extend(vec![0.0f32; 2_400]);
        assert!(AudioClip::new(samples).is_effectively_silent());
    }

    /// Deterministic noise, uniform in `-amplitude..amplitude` (RMS about `amplitude / 1.73`).
    fn noise(len: usize, amplitude: f32, seed: u32) -> Vec<f32> {
        let mut state = seed.max(1);
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32 * 2.0 - 1.0) * amplitude
            })
            .collect()
    }

    fn ms(ms: usize) -> usize {
        ms * SAMPLE_RATE as usize / 1000
    }

    /// A quiet floor with `burst` of louder noise (a whisper is unvoiced, so noise is a fair stand-in) at `at`.
    fn floor_with_burst(total_ms: usize, at_ms: usize, burst_ms: usize, burst_amplitude: f32) -> AudioClip {
        let mut samples = noise(ms(total_ms), 0.0007, 7);
        let burst = noise(ms(burst_ms), burst_amplitude, 11);
        for (s, b) in samples[ms(at_ms)..].iter_mut().zip(burst) {
            *s += b;
        }
        AudioClip::new(samples)
    }

    #[test]
    fn digital_silence_and_the_bare_hardware_floor_are_silent() {
        assert!(AudioClip::silence(3.0).is_effectively_silent());
        let hardware_floor = AudioClip::new(noise(ms(2_000), 0.0012, 3));
        assert!(hardware_floor.peak() < WHISPER_MIN_PEAK);
        assert!(hardware_floor.is_effectively_silent());
    }

    #[test]
    fn steady_room_hiss_is_silent() {
        let hiss = AudioClip::new(noise(ms(3_000), 0.0038, 5));
        assert!(hiss.rms() > 0.002 && hiss.rms() < SPEECH_RMS, "rms {}", hiss.rms());
        assert!(hiss.peak() >= WHISPER_MIN_PEAK);
        assert!(hiss.is_effectively_silent());
    }

    fn after_digital_zeros(zero_ms: usize, clip: AudioClip) -> AudioClip {
        let mut samples = vec![0.0; ms(zero_ms)];
        samples.extend(clip.samples);
        AudioClip::new(samples)
    }

    #[test]
    fn hiss_after_a_bluetooth_link_s_digital_zeros_is_silent() {
        let hiss = after_digital_zeros(250, AudioClip::new(noise(ms(800), 0.0038, 5)));
        assert!(hiss.rms() < SPEECH_RMS && hiss.peak() >= WHISPER_MIN_PEAK);
        assert!(hiss.is_effectively_silent(), "the zeros are not the floor the hiss is measured against");
    }

    #[test]
    fn a_whisper_after_a_bluetooth_link_s_digital_zeros_is_speech() {
        let whisper = after_digital_zeros(250, floor_with_burst(800, 200, 300, 0.006));
        assert!(whisper.rms() < SPEECH_RMS && whisper.peak() < SPEECH_PEAK);
        assert!(!whisper.is_effectively_silent());
    }

    #[test]
    fn a_quiet_key_click_is_silent() {
        let click = floor_with_burst(1_000, 500, 30, 0.009);
        assert!(click.peak() >= WHISPER_MIN_PEAK && click.peak() < SPEECH_PEAK);
        assert!(click.is_effectively_silent());
    }

    #[test]
    fn a_whisper_over_a_quiet_floor_is_speech() {
        for amplitude in [0.004, 0.006, 0.009] {
            let whisper = floor_with_burst(1_000, 300, 300, amplitude);
            assert!(whisper.rms() < SPEECH_RMS && whisper.peak() < SPEECH_PEAK, "{amplitude}");
            assert!(!whisper.is_effectively_silent(), "{amplitude}");
        }
    }

    #[test]
    fn a_short_whisper_inside_a_long_quiet_clip_is_speech() {
        let whisper = floor_with_burst(5_000, 2_000, 300, 0.009);
        assert!(whisper.rms() < 0.002, "rms {}", whisper.rms());
        assert!(!whisper.is_effectively_silent());
    }

    #[test]
    fn a_whisper_shorter_than_a_syllable_is_silent() {
        assert!(floor_with_burst(1_000, 300, 60, 0.009).is_effectively_silent());
    }

    #[test]
    fn whisper_level_clips_under_the_minimum_length_are_silent() {
        assert!(floor_with_burst(110, 0, 110, 0.009).is_effectively_silent());
    }
}
