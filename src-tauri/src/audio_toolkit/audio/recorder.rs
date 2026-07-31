use std::{
    io::Error,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, Sample, SizedSample,
};

use crate::audio_toolkit::{
    audio::{AudioVisualiser, FrameResampler},
    constants,
    vad::{self, VadFrame},
    VoiceActivityDetector,
};

/// Only flush a segment after this much silence, so cuts land between
/// sentences instead of inside a word. 20 frames x 30 ms = 600 ms.
const SEGMENT_SILENCE_FRAMES: usize = 20;

/// Never flush a segment shorter than this — accuracy drops sharply on very
/// short clips.
const MIN_SEGMENT_SAMPLES: usize = constants::WHISPER_SAMPLE_RATE as usize * 2;

enum Cmd {
    Start,
    Stop(mpsc::Sender<RecordingOutput>),
    Shutdown,
}

/// The audio captured during one recording session.
pub struct RecordingOutput {
    /// The complete VAD-filtered audio for the session.
    pub samples: Vec<f32>,
    /// How many leading samples of `samples` were already handed to the segment
    /// callback while recording. The caller only needs to process the rest.
    pub streamed: usize,
}

pub struct AudioRecorder {
    device: Option<Device>,
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    level_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
    segment_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
    pause_flag: Option<Arc<AtomicBool>>,
}

impl AudioRecorder {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(AudioRecorder {
            device: None,
            cmd_tx: None,
            worker_handle: None,
            vad: None,
            level_cb: None,
            segment_cb: None,
            pause_flag: None,
        })
    }

    pub fn with_vad(mut self, vad: Box<dyn VoiceActivityDetector>) -> Self {
        self.vad = Some(Arc::new(Mutex::new(vad)));
        self
    }

    pub fn with_level_callback<F>(mut self, cb: F) -> Self
    where
        F: Fn(Vec<f32>) + Send + Sync + 'static,
    {
        self.level_cb = Some(Arc::new(cb));
        self
    }

    /// Registers a callback that receives speech segments at silence
    /// boundaries while recording is still in progress.
    ///
    /// The callback runs on the audio consumer thread, so it must return
    /// immediately — hand the segment to another thread rather than doing any
    /// real work inside it, or audio capture will stall.
    pub fn with_segment_callback<F>(mut self, cb: F) -> Self
    where
        F: Fn(Vec<f32>) + Send + Sync + 'static,
    {
        self.segment_cb = Some(Arc::new(cb));
        self
    }

    pub fn with_pause_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.pause_flag = Some(flag);
        self
    }

    pub fn open(&mut self, device: Option<Device>) -> Result<(), Box<dyn std::error::Error>> {
        if self.worker_handle.is_some() {
            return Ok(()); // already open
        }

        let (sample_tx, sample_rx) = mpsc::channel::<Vec<f32>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();

        let host = crate::audio_toolkit::get_cpal_host();
        let device = match device {
            Some(dev) => dev,
            None => host
                .default_input_device()
                .ok_or_else(|| Error::new(std::io::ErrorKind::NotFound, "No input device found"))?,
        };

        let thread_device = device.clone();
        let vad = self.vad.clone();
        // Move the optional level callback into the worker thread
        let level_cb = self.level_cb.clone();
        let segment_cb = self.segment_cb.clone();
        let pause_flag = self.pause_flag.clone();

        let worker = std::thread::spawn(move || {
            let config = AudioRecorder::get_preferred_config(&thread_device)
                .expect("failed to fetch preferred config");

            let sample_rate = config.sample_rate().0;
            let channels = config.channels() as usize;

            log::info!(
                "Using device: {:?}\nSample rate: {}\nChannels: {}\nFormat: {:?}",
                thread_device.name(),
                sample_rate,
                channels,
                config.sample_format()
            );

            let stream = match config.sample_format() {
                cpal::SampleFormat::U8 => {
                    AudioRecorder::build_stream::<u8>(&thread_device, &config, sample_tx, channels)
                        .unwrap()
                }
                cpal::SampleFormat::I8 => {
                    AudioRecorder::build_stream::<i8>(&thread_device, &config, sample_tx, channels)
                        .unwrap()
                }
                cpal::SampleFormat::I16 => {
                    AudioRecorder::build_stream::<i16>(&thread_device, &config, sample_tx, channels)
                        .unwrap()
                }
                cpal::SampleFormat::I32 => {
                    AudioRecorder::build_stream::<i32>(&thread_device, &config, sample_tx, channels)
                        .unwrap()
                }
                cpal::SampleFormat::F32 => {
                    AudioRecorder::build_stream::<f32>(&thread_device, &config, sample_tx, channels)
                        .unwrap()
                }
                _ => panic!("unsupported sample format"),
            };

            stream.play().expect("failed to start stream");

            // keep the stream alive while we process samples
            run_consumer(
                sample_rate,
                vad,
                sample_rx,
                cmd_rx,
                level_cb,
                segment_cb,
                pause_flag,
            );
            // stream is dropped here, after run_consumer returns
        });

        self.device = Some(device);
        self.cmd_tx = Some(cmd_tx);
        self.worker_handle = Some(worker);

        Ok(())
    }

    pub fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tx) = &self.cmd_tx {
            tx.send(Cmd::Start)?;
        }
        Ok(())
    }

    pub fn stop(&self) -> Result<RecordingOutput, Box<dyn std::error::Error>> {
        let (resp_tx, resp_rx) = mpsc::channel();
        if let Some(tx) = &self.cmd_tx {
            tx.send(Cmd::Stop(resp_tx))?;
        }
        Ok(resp_rx.recv()?) // wait for the samples
    }

    pub fn close(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        self.device = None;
        Ok(())
    }

    fn build_stream<T>(
        device: &cpal::Device,
        config: &cpal::SupportedStreamConfig,
        sample_tx: mpsc::Sender<Vec<f32>>,
        channels: usize,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: Sample + SizedSample + Send + 'static,
        f32: cpal::FromSample<T>,
    {
        let mut output_buffer = Vec::new();

        let stream_cb = move |data: &[T], _: &cpal::InputCallbackInfo| {
            output_buffer.clear();

            if channels == 1 {
                // Direct conversion without intermediate Vec
                output_buffer.extend(data.iter().map(|&sample| sample.to_sample::<f32>()));
            } else {
                // Convert to mono directly
                let frame_count = data.len() / channels;
                output_buffer.reserve(frame_count);

                for frame in data.chunks_exact(channels) {
                    let mono_sample = frame
                        .iter()
                        .map(|&sample| sample.to_sample::<f32>())
                        .sum::<f32>()
                        / channels as f32;
                    output_buffer.push(mono_sample);
                }
            }

            if sample_tx.send(output_buffer.clone()).is_err() {
                log::error!("Failed to send samples");
            }
        };

        device.build_input_stream(
            &config.clone().into(),
            stream_cb,
            |err| log::error!("Stream error: {}", err),
            None,
        )
    }

    fn get_preferred_config(
        device: &cpal::Device,
    ) -> Result<cpal::SupportedStreamConfig, Box<dyn std::error::Error>> {
        let supported_configs = device.supported_input_configs()?;
        let mut best_config: Option<cpal::SupportedStreamConfigRange> = None;

        // Try to find a config that supports 16kHz, prioritizing better formats
        for config_range in supported_configs {
            if config_range.min_sample_rate().0 <= constants::WHISPER_SAMPLE_RATE
                && config_range.max_sample_rate().0 >= constants::WHISPER_SAMPLE_RATE
            {
                match best_config {
                    None => best_config = Some(config_range),
                    Some(ref current) => {
                        // Prioritize F32 > I16 > I32 > others
                        let score = |fmt: cpal::SampleFormat| match fmt {
                            cpal::SampleFormat::F32 => 4,
                            cpal::SampleFormat::I16 => 3,
                            cpal::SampleFormat::I32 => 2,
                            _ => 1,
                        };

                        if score(config_range.sample_format()) > score(current.sample_format()) {
                            best_config = Some(config_range);
                        }
                    }
                }
            }
        }

        if let Some(config) = best_config {
            return Ok(config.with_sample_rate(cpal::SampleRate(constants::WHISPER_SAMPLE_RATE)));
        }

        // If no config supports 16kHz, fall back to default
        Ok(device.default_input_config()?)
    }
}

/// Collects VAD-filtered speech for a session and hands it out in segments at
/// silence boundaries, so transcription can begin before the user stops
/// talking. The full buffer is still kept, because callers need the whole
/// recording (history stores the original audio).
struct SegmentAccumulator {
    samples: Vec<f32>,
    /// Index into `samples` up to which segments have already been emitted.
    cursor: usize,
    /// Consecutive non-speech frames since the last speech frame.
    silence_frames: usize,
}

impl SegmentAccumulator {
    fn new() -> Self {
        Self {
            samples: Vec::new(),
            cursor: 0,
            silence_frames: 0,
        }
    }

    fn reset(&mut self) {
        self.samples.clear();
        self.cursor = 0;
        self.silence_frames = 0;
    }

    fn push_speech(&mut self, buf: &[f32]) {
        self.samples.extend_from_slice(buf);
        self.silence_frames = 0;
    }

    /// Records one non-speech frame, returning a segment once the pause is long
    /// enough and enough speech has piled up behind it.
    fn push_silence(&mut self) -> Option<Vec<f32>> {
        self.silence_frames += 1;

        if self.silence_frames < SEGMENT_SILENCE_FRAMES
            || self.samples.len() - self.cursor < MIN_SEGMENT_SAMPLES
        {
            return None;
        }

        let segment = self.samples[self.cursor..].to_vec();
        self.cursor = self.samples.len();
        self.silence_frames = 0;
        Some(segment)
    }

    fn finish(&mut self) -> RecordingOutput {
        let streamed = self.cursor.min(self.samples.len());
        self.cursor = 0;
        self.silence_frames = 0;
        RecordingOutput {
            samples: std::mem::take(&mut self.samples),
            streamed,
        }
    }
}

fn run_consumer(
    in_sample_rate: u32,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    sample_rx: mpsc::Receiver<Vec<f32>>,
    cmd_rx: mpsc::Receiver<Cmd>,
    level_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
    segment_cb: Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
    pause_flag: Option<Arc<AtomicBool>>,
) {
    let mut frame_resampler = FrameResampler::new(
        in_sample_rate as usize,
        constants::WHISPER_SAMPLE_RATE as usize,
        Duration::from_millis(30),
    );

    let mut accumulator = SegmentAccumulator::new();
    let mut recording = false;

    // ---------- spectrum visualisation setup ---------------------------- //
    const BUCKETS: usize = 16;
    const WINDOW_SIZE: usize = 512;
    let mut visualizer = AudioVisualiser::new(
        in_sample_rate,
        WINDOW_SIZE,
        BUCKETS,
        400.0,  // vocal_min_hz
        4000.0, // vocal_max_hz
    );

    fn handle_frame(
        samples: &[f32],
        recording: bool,
        vad: &Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
        acc: &mut SegmentAccumulator,
        segment_cb: &Option<Arc<dyn Fn(Vec<f32>) + Send + Sync + 'static>>,
    ) {
        if !recording {
            return;
        }

        let Some(vad_arc) = vad else {
            acc.push_speech(samples);
            return;
        };

        // Scoped so the VAD lock is released before the callback runs.
        let is_speech = {
            let mut det = vad_arc.lock().unwrap();
            match det.push_frame(samples).unwrap_or(VadFrame::Speech(samples)) {
                VadFrame::Speech(buf) => {
                    acc.push_speech(buf);
                    true
                }
                VadFrame::Noise => false,
            }
        };

        if is_speech {
            return;
        }

        if let Some(cb) = segment_cb {
            if let Some(segment) = acc.push_silence() {
                cb(segment);
            }
        }
    }

    loop {
        let raw = match sample_rx.recv() {
            Ok(s) => s,
            Err(_) => break, // stream closed
        };

        // ---------- spectrum processing ---------------------------------- //
        if let Some(buckets) = visualizer.feed(&raw) {
            if let Some(cb) = &level_cb {
                cb(buckets);
            }
        }

        // ---------- existing pipeline ------------------------------------ //
        let is_paused = pause_flag
            .as_ref()
            .map_or(false, |f| f.load(Ordering::Relaxed));
        if !is_paused {
            frame_resampler.push(&raw, &mut |frame: &[f32]| {
                handle_frame(frame, recording, &vad, &mut accumulator, &segment_cb)
            });
        }

        // non-blocking check for a command
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                Cmd::Start => {
                    accumulator.reset();
                    recording = true;
                    visualizer.reset(); // Reset visualization buffer
                    if let Some(v) = &vad {
                        v.lock().unwrap().reset();
                    }
                }
                Cmd::Stop(reply_tx) => {
                    recording = false;

                    // Drain any audio chunks that were captured but not yet consumed
                    while let Ok(remaining) = sample_rx.try_recv() {
                        frame_resampler.push(&remaining, &mut |frame: &[f32]| {
                            handle_frame(frame, true, &vad, &mut accumulator, &segment_cb)
                        });
                    }

                    frame_resampler.finish(&mut |frame: &[f32]| {
                        handle_frame(frame, true, &vad, &mut accumulator, &segment_cb)
                    });

                    let _ = reply_tx.send(accumulator.finish());
                }
                Cmd::Shutdown => return,
            }
        }
    }
}
