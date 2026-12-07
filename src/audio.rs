use rodio::{OutputStream, Sink, Source};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const SAMPLE_RATE: u32 = 48_000;
const CHORD_SECONDS: f64 = 10.0;
const CHIME_NOTES: [f64; 5] = [293.66, 369.99, 440.0, 554.37, 659.25];
const CHORDS: [[f64; 4]; 4] = [
    [146.83, 185.00, 220.00, 277.18], // Dmaj7
    [146.83, 185.00, 220.00, 246.94], // Bm7
    [196.00, 246.94, 185.00, 277.18], // Gmaj7(#11)
    [220.00, 277.18, 329.63, 207.65], // Amaj7
];
const BASS_NOTES: [f64; 4] = [73.42, 61.74, 49.00, 55.00];

struct AudioControls {
    volume: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

pub struct SpaceAudio {
    volume: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}

impl SpaceAudio {
    pub fn start(initial_volume: f32, muted: bool) -> Self {
        let volume = Arc::new(AtomicU32::new(volume_bits(initial_volume)));
        let muted = Arc::new(AtomicBool::new(muted));
        let paused = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let controls = AudioControls {
            volume: Arc::clone(&volume),
            muted: Arc::clone(&muted),
            paused: Arc::clone(&paused),
        };
        let thread_running = Arc::clone(&running);

        let spawn_result = thread::Builder::new()
            .name("space-audio".to_owned())
            .spawn(move || {
                let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
                    thread_running.store(false, Ordering::Relaxed);
                    return;
                };
                let Ok(sink) = Sink::try_new(&stream_handle) else {
                    thread_running.store(false, Ordering::Relaxed);
                    return;
                };

                sink.append(SpaceDroneSource::new(controls));
                while thread_running.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(40));
                }
                sink.stop();
            });

        if spawn_result.is_err() {
            running.store(false, Ordering::Relaxed);
        }

        Self {
            volume,
            muted,
            paused,
            running,
        }
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume_bits(volume), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }
}

impl Drop for SpaceAudio {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

fn volume_bits(volume: f32) -> u32 {
    let safe_volume = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    safe_volume.to_bits()
}

struct SpaceDroneSource {
    controls: AudioControls,
    sample_rate: u32,
    frame: u64,
    channel: u16,
    frame_samples: [f32; 2],
    current_gain: f64,
    phase: [[f64; 16]; 2],
    pad_filter: [[f64; 16]; 2],
    bass_phase: [f64; 2],
    chime_phase: [f64; 3],
    chime_started: [u64; 3],
    chime_frequency: [f64; 3],
    chime_active: [bool; 3],
    next_chime: u64,
    chime_number: u64,
    active_chime: usize,
    delay_left: Vec<f64>,
    delay_right: Vec<f64>,
    delay_cursor_left: usize,
    delay_cursor_right: usize,
}

impl SpaceDroneSource {
    fn new(controls: AudioControls) -> Self {
        let sample_rate = SAMPLE_RATE;
        Self {
            controls,
            sample_rate,
            frame: 0,
            channel: 0,
            frame_samples: [0.0; 2],
            current_gain: 0.0,
            phase: [[0.0; 16]; 2],
            pad_filter: [[0.0; 16]; 2],
            bass_phase: [0.0; 2],
            chime_phase: [0.0; 3],
            chime_started: [0; 3],
            chime_frequency: [0.0; 3],
            chime_active: [false; 3],
            next_chime: (3.3 * sample_rate as f64) as u64,
            chime_number: 0,
            active_chime: 0,
            delay_left: vec![0.0; (sample_rate as f64 * 0.42) as usize],
            delay_right: vec![0.0; (sample_rate as f64 * 0.58) as usize],
            delay_cursor_left: 0,
            delay_cursor_right: 0,
        }
    }

    fn render_frame(&mut self) {
        let seconds = self.frame as f64 / self.sample_rate as f64;
        let chord_position = seconds / CHORD_SECONDS;
        let chord_index = chord_position.floor() as usize % CHORDS.len();
        let next_chord = (chord_index + 1) % CHORDS.len();
        let progress = chord_position.fract();
        let crossfade = if progress >= 0.8 {
            (1.0 - (PI * ((progress - 0.8) / 0.2)).cos()) * 0.5
        } else {
            0.0
        };
        let cutoff = 675.0 + 225.0 * (2.0 * PI * 0.05 * seconds).sin();
        let filter_coefficient = 1.0 - (-2.0 * PI * cutoff / self.sample_rate as f64).exp();
        let detune = [0.996, 1.004];
        let mut pads = [0.0; 2];

        for side in 0..2 {
            for voice in 0..4 {
                let old_index = chord_index * 4 + voice;
                let next_index = next_chord * 4 + voice;
                for (voice_index, weight) in [(old_index, 1.0 - crossfade), (next_index, crossfade)]
                {
                    let frequency = CHORDS[voice_index / 4][voice_index % 4] * detune[side];
                    self.phase[side][voice_index] = (self.phase[side][voice_index]
                        + 2.0 * PI * frequency / self.sample_rate as f64)
                        .rem_euclid(2.0 * PI);
                    let phase = self.phase[side][voice_index];
                    let input = phase.sin() + (2.0 * phase).sin() * 0.08;
                    self.pad_filter[side][voice_index] +=
                        filter_coefficient * (input - self.pad_filter[side][voice_index]);
                    pads[side] += self.pad_filter[side][voice_index] * weight;
                }
            }

            let bass_frequency =
                BASS_NOTES[chord_index] * (1.0 - crossfade) + BASS_NOTES[next_chord] * crossfade;
            self.bass_phase[side] = (self.bass_phase[side]
                + 2.0 * PI * bass_frequency * detune[side] / self.sample_rate as f64)
                .rem_euclid(2.0 * PI);
        }

        if self.frame >= self.next_chime {
            self.chime_number = self.chime_number.wrapping_add(1);
            self.active_chime = (self.active_chime + 1) % self.chime_active.len();
            self.chime_active[self.active_chime] = true;
            self.chime_started[self.active_chime] = self.frame;
            self.chime_frequency[self.active_chime] =
                CHIME_NOTES[(self.chime_number as usize) % CHIME_NOTES.len()];
            let interval = 2.8 + ((self.chime_number.wrapping_mul(37) % 18) as f64) / 10.0;
            self.next_chime = self.frame + (interval * self.sample_rate as f64) as u64;
        }

        let mut chime = 0.0;
        for voice in 0..self.chime_active.len() {
            if self.chime_active[voice] {
                let age = (self.frame - self.chime_started[voice]) as f64 / self.sample_rate as f64;
                if age > 10.0 {
                    self.chime_active[voice] = false;
                    continue;
                }
                let attack = (age / 0.04).clamp(0.0, 1.0);
                let envelope = attack * (-age / 3.2).exp();
                self.chime_phase[voice] = (self.chime_phase[voice]
                    + 2.0 * PI * self.chime_frequency[voice] / self.sample_rate as f64)
                    .rem_euclid(2.0 * PI);
                chime += (self.chime_phase[voice].sin()
                    + 0.12 * (2.0 * self.chime_phase[voice]).sin())
                    * envelope;
            }
        }

        let delayed_left = self.delay_left[self.delay_cursor_left];
        let delayed_right = self.delay_right[self.delay_cursor_right];
        let chime_input = chime * 0.035;
        self.delay_left[self.delay_cursor_left] = chime_input + delayed_left * 0.36;
        self.delay_right[self.delay_cursor_right] = chime_input + delayed_right * 0.36;
        self.delay_cursor_left += 1;
        self.delay_cursor_right += 1;
        if self.delay_cursor_left == self.delay_left.len() {
            self.delay_cursor_left = 0;
        }
        if self.delay_cursor_right == self.delay_right.len() {
            self.delay_cursor_right = 0;
        }

        let target_gain = f64::from(f32::from_bits(self.controls.volume.load(Ordering::Relaxed)))
            * if self.controls.muted.load(Ordering::Relaxed)
                || self.controls.paused.load(Ordering::Relaxed)
            {
                0.0
            } else {
                1.0
            };
        let gain_step = 1.0 - (-1.0 / (0.025 * self.sample_rate as f64)).exp();
        self.current_gain += gain_step * (target_gain - self.current_gain);

        for side in 0..2 {
            let bass = self.bass_phase[side].sin() * 0.055;
            let direct_chime = chime * 0.035;
            let delayed = if side == 0 {
                delayed_left
            } else {
                delayed_right
            };
            let mix =
                (pads[side] * 0.031 + bass + direct_chime + delayed * 0.72) * self.current_gain;
            self.frame_samples[side] = ((mix * 2.0).tanh() * 0.22) as f32;
        }

        self.frame += 1;
    }
}

impl Iterator for SpaceDroneSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.channel == 0 {
            self.render_frame();
        }
        let sample = self.frame_samples[self.channel as usize];
        self.channel = (self.channel + 1) % 2;
        Some(sample)
    }
}

impl Source for SpaceDroneSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        2
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioControls, SpaceDroneSource};
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::sync::Arc;

    #[test]
    fn generated_samples_are_finite_and_in_range() {
        let controls = AudioControls {
            volume: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            muted: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
        };
        let mut source = SpaceDroneSource::new(controls);
        source.frame = u64::from(source.sample_rate) * 10 - 128;
        source.next_chime = source.frame;

        for sample in source.take(24_000) {
            assert!(sample.is_finite());
            assert!((-1.0..=1.0).contains(&sample));
        }
    }
}
