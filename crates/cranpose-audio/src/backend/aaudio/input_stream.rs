#![expect(
    unsafe_code,
    reason = "runs the recorder in an AAudio stream's callback"
)]

use std::{
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

use cranpose_services::AudioError;

use super::{
    library::{Library, monotonic_nanos},
    stream::{
        Direction, FORMAT_PCM_FLOAT, FORMAT_PCM_I16, InputCallback, Leaked, RawSamples, Running,
        SHARING_MODE_EXCLUSIVE, SHARING_MODE_SHARED, Stream, input_data_callback,
    },
};
use crate::backend::{
    atomic_duration::AtomicDuration,
    hardware_position::HardwarePosition,
    microphone::{InputFormat, InputPreset, Recorder, captured_at},
};

const INPUT_PRESET_GENERIC: i32 = 1;
const INPUT_PRESET_VOICE_RECOGNITION: i32 = 6;
const INPUT_PRESET_VOICE_COMMUNICATION: i32 = 7;
const INPUT_PRESET_VOICE_PERFORMANCE: i32 = 10;
// Most Android low-latency capture HALs run natively at 48 kHz; requesting it avoids AudioFlinger
// resampling when supported.
const PREFERRED_SAMPLE_RATE: i32 = 48_000;
// Pre-allocated conversion buffer for PCM_I16 callbacks so the real-time audio thread never
// allocates.
const SCRATCH_SAMPLES: usize = 8_192;
// A voice is one channel. The device mixes several microphones down to it.
const CHANNELS: i32 = 1;
// The oldest age of a buffer that a capture time can have
const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(1);
// The word of a capture time that the owner thread has not published.
const UNKNOWN: i64 = i64::MIN;

// What the owner thread and the callback tell each other about the stream's timing.
pub(super) struct Timing {
    // The capture time on `CLOCK_MONOTONIC` of the stream's frame 0, from the stream's last
    // timestamp. The callback finds the time of its buffer from the stream's count of frames read.
    frame_zero_nanos: AtomicI64,
    // How old the first frame of the last record call was.
    pub(super) age: AtomicDuration,
}

impl Timing {
    pub(super) fn new() -> Self {
        Self {
            frame_zero_nanos: AtomicI64::new(UNKNOWN),
            age: AtomicDuration::new(),
        }
    }

    fn frame_zero(&self) -> Option<HardwarePosition> {
        match self.frame_zero_nanos.load(Ordering::Relaxed) {
            UNKNOWN => None,
            nano_time => Some(HardwarePosition {
                frame_position: 0,
                nano_time,
            }),
        }
    }
}

struct DataContext {
    library: &'static Library,
    recorder: Box<dyn Recorder>,
    timing: Arc<Timing>,
    scratch: Vec<f32>,
}

// An open input stream (16-bit PCM or 32-bit float) that runs a recorder. Dropping it closes the
// stream, then drops the recorder on the dropping thread: the stream is declared first, so it
// drops first.
pub(super) struct InputStream {
    stream: Stream,
    _data: Leaked<DataContext>,
}

impl Deref for InputStream {
    type Target = Stream;

    fn deref(&self) -> &Stream {
        &self.stream
    }
}

impl InputStream {
    // `connected` turns false when AAudio reports the stream lost.
    pub(super) fn open(
        recorder: Box<dyn Recorder>,
        preset: InputPreset,
        timing: Arc<Timing>,
        connected: Arc<AtomicBool>,
    ) -> Result<Self, AudioError> {
        let library = Library::load()?;
        let data = Leaked::new(DataContext {
            library,
            recorder,
            timing,
            scratch: vec![0.0; SCRATCH_SAMPLES],
        });
        let primary_preset = match preset {
            InputPreset::VoiceRecognition => INPUT_PRESET_VOICE_RECOGNITION,
            InputPreset::VoiceCommunication => INPUT_PRESET_VOICE_COMMUNICATION,
            InputPreset::VoicePerformance => INPUT_PRESET_VOICE_PERFORMANCE,
            InputPreset::Generic => INPUT_PRESET_GENERIC,
        };
        let fallback_preset = if primary_preset == INPUT_PRESET_VOICE_PERFORMANCE {
            INPUT_PRESET_VOICE_RECOGNITION
        } else {
            primary_preset
        };
        // Prefer PCM_I16 + EXCLUSIVE + 48 kHz to hit hardware MMAP / FastCapture on Android HALs
        // that reject float or shared input, falling back cleanly to the universal float+shared
        // configuration when needed.
        let attempts = [
            Direction::Input {
                preset: primary_preset,
                format: FORMAT_PCM_I16,
                sharing: SHARING_MODE_EXCLUSIVE,
                sample_rate: Some(PREFERRED_SAMPLE_RATE),
            },
            Direction::Input {
                preset: fallback_preset,
                format: FORMAT_PCM_I16,
                sharing: SHARING_MODE_EXCLUSIVE,
                sample_rate: Some(PREFERRED_SAMPLE_RATE),
            },
            Direction::Input {
                preset: fallback_preset,
                format: FORMAT_PCM_I16,
                sharing: SHARING_MODE_EXCLUSIVE,
                sample_rate: None,
            },
            Direction::Input {
                preset: fallback_preset,
                format: FORMAT_PCM_FLOAT,
                sharing: SHARING_MODE_SHARED,
                sample_rate: None,
            },
        ];
        let mut last_error = None;
        let mut opened = None;
        for (index, direction) in attempts.into_iter().enumerate() {
            if index == 1 && primary_preset == fallback_preset {
                continue;
            }
            // SAFETY: `data` is the `DataContext` that `input_data_callback` reads, and it lives
            // until the stream closes: `InputStream` declares it after the stream.
            match unsafe {
                Stream::open(
                    library,
                    direction,
                    CHANNELS,
                    input_data_callback::<DataContext>,
                    data.as_ptr(),
                    Arc::clone(&connected),
                )
            } {
                Ok(stream) => {
                    opened = Some(stream);
                    break;
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }
        let stream = match opened {
            Some(stream) => stream,
            None => {
                return Err(last_error.unwrap_or_else(|| {
                    AudioError::Backend("failed to open the AAudio input stream".into())
                }));
            }
        };
        let burst = stream.frames_per_burst();
        let capacity = stream.buffer_capacity_in_frames();
        if burst > 0 && capacity > 0 {
            let target = burst.saturating_mul(2).min(capacity);
            let _ = stream.set_buffer_size_in_frames(target);
        }
        Ok(Self {
            stream,
            _data: data,
        })
    }

    // Reads the stream's timestamp and publishes the capture time of its frame 0. The thread that
    // owns the stream calls this, so the real-time callback does no extra work. Returns whether a
    // time was published.
    pub(super) fn publish_timing(&self, timing: &Timing) -> bool {
        let frame_zero = self
            .timestamp()
            .and_then(|position| position.time_of(0, self.sample_rate()))
            .and_then(|nanos| i64::try_from(nanos).ok())
            .filter(|&nanos| nanos != UNKNOWN);
        if let Some(nanos) = frame_zero {
            timing.frame_zero_nanos.store(nanos, Ordering::Relaxed);
        }
        frame_zero.is_some()
    }
}

impl InputCallback for DataContext {
    fn library(&self) -> &'static Library {
        self.library
    }

    fn run_input(
        &mut self,
        stream: &Running,
        audio: RawSamples<'_>,
        sample_rate: i32,
        channels: usize,
    ) -> bool {
        let total_samples = match audio {
            RawSamples::I16(samples) => samples.len(),
            RawSamples::F32(samples) => samples.len(),
        };
        // The stream's number of this buffer's first frame, in AAudio's count of frames read: the
        // count of the timestamp's position.
        let first = (stream.frames_read() - (total_samples / channels) as i64).max(0);
        let now = monotonic_nanos();
        let format = InputFormat {
            sample_rate: sample_rate as f32,
            channels,
        };
        let deliver =
            |recorder: &mut dyn Recorder, timing: &Timing, chunk_first: i64, samples: &[f32]| {
                // A platform whose timestamp counts from another start gives an age of seconds, which
                // says nothing: such a buffer has no capture time.
                let age = timing
                    .frame_zero()
                    .and_then(|zero| zero.age(chunk_first, now, sample_rate))
                    .filter(|age| *age < MAX_AGE);
                if let Some(age) = age {
                    timing.age.store(age);
                }
                recorder.record(samples, format, age.and_then(captured_at));
            };
        match audio {
            RawSamples::F32(samples) => deliver(&mut *self.recorder, &self.timing, first, samples),
            RawSamples::I16(samples) => {
                let max_frames = (self.scratch.len() / channels).max(1);
                let chunk_samples = max_frames * channels;
                let mut offset_frames = 0i64;
                for chunk in samples.chunks(chunk_samples) {
                    for (dst, &src) in self.scratch[..chunk.len()].iter_mut().zip(chunk) {
                        *dst = f32::from(src) * (1.0 / 32768.0);
                    }
                    deliver(
                        &mut *self.recorder,
                        &self.timing,
                        first + offset_frames,
                        &self.scratch[..chunk.len()],
                    );
                    offset_frames += (chunk.len() / channels) as i64;
                }
            }
        }
        true
    }
}
