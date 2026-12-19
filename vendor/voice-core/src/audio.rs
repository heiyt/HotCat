//! Device callbacks only move samples. Inference, AEC and network I/O run outside them.
pub use crate::audio_codec::{decode, wav};
use crate::{speaker::Speaker, Profile, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
pub type Frame = [i16; 320];
pub const RATE: u32 = 16000;
const CAPTURE_FRAMES: usize = 50;
pub fn power(frame: &[i16]) -> f32 {
    (frame.iter().map(|&s| (s as f32).powi(2)).sum::<f32>() / frame.len().max(1) as f32).sqrt()
        / 32768.
}
// Low-pass FIR before fractional decimation. State spans device callbacks.
struct Sink {
    tx: SyncSender<Frame>,
    frame: Frame,
    pos: usize,
    hz: u32,
    phase: u32,
    ring: [f32; 32],
    head: usize,
    taps: [f32; 31],
}
impl Sink {
    fn new(hz: u32, tx: SyncSender<Frame>) -> Self {
        let cutoff = (7000. / hz as f32).min(0.48);
        let taps = std::array::from_fn(|i| {
            let x = (i as f32 - 15.) * std::f32::consts::PI;
            let sinc = if i == 15 {
                2. * cutoff
            } else {
                (x * 2. * cutoff).sin() / x
            };
            sinc * (0.54 - 0.46 * (i as f32 * std::f32::consts::TAU / 30.).cos())
        });
        Self {
            tx,
            frame: [0; 320],
            pos: 0,
            hz,
            phase: 0,
            ring: [0.; 32],
            head: 0,
            taps,
        }
    }
    fn push(&mut self, v: f32) {
        self.ring[self.head] = v;
        self.head = (self.head + 1) & 31;
        self.phase += RATE;
        while self.phase >= self.hz {
            self.phase -= self.hz;
            let x = self
                .taps
                .iter()
                .enumerate()
                .map(|(i, k)| self.ring[(self.head + 31 - i) & 31] * k)
                .sum::<f32>();
            self.frame[self.pos] = (x * 32768.) as i16;
            self.pos += 1;
            if self.pos == 320 {
                let _ = self.tx.try_send(self.frame);
                self.pos = 0;
            }
        }
    }
}

// Observe the signal before echo cancellation or speaker filtering. Never
// store frames. One window is 25 frames of 20 ms each.
#[derive(Default)]
struct Meter {
    frames: u8,
    peak: u32,
}
impl Meter {
    fn observe(&mut self, frame: &Frame, out: &Playback) {
        self.peak = self.peak.max((power(frame) * 100_000.) as u32);
        self.frames += 1;
        if self.frames < 25 {
            return;
        }
        let previous = out.streak.load(Ordering::Relaxed);
        // Negative runs match the measured UACDemo flat floor. Neither a
        // muted mic (zero) nor an ordinary quiet room counts as a match.
        let next = match self.peak {
            12..=21 => previous.min(0).saturating_sub(1),
            60.. => previous.max(0).saturating_add(1),
            _ => 0,
        };
        out.raw_peak.store(self.peak, Ordering::Relaxed);
        out.streak.store(next, Ordering::Release);
        *self = Self::default();
    }
}

#[derive(Default)]
pub struct Levels {
    pub raw_peak: u32,
    pub streak: i32,
    pub rendered_ms: u64,
    pub signal_ms: u64,
}

#[derive(Default)]
struct Playback {
    queue: Mutex<VecDeque<i16>>,
    volume: AtomicU32,
    failed: AtomicBool,
    ticks: AtomicU32,
    raw_peak: AtomicU32,
    streak: AtomicI32,
    rendered: AtomicU64,
    signal: AtomicU64,
}
impl Playback {
    // The device callback may run without pacing (ALSA null). Never hold
    // the playback lock while filtering the echo reference or filling silence.
    fn render<T: SizedSample + FromSample<i16>>(&self, data: &mut [T], channels: usize) {
        let mut count = 0;
        let mut signal = 0;
        let mut peak = 0u16;
        if let Ok(mut queue) = self.queue.try_lock() {
            count = queue.len().min(data.len() / channels);
            for (row, s) in data.chunks_exact_mut(channels).zip(queue.drain(..count)) {
                signal += u64::from(s.unsigned_abs() > 32);
                peak = peak.max(s.unsigned_abs());
                row.fill(T::from_sample(s));
            }
        }
        data[count * channels..].fill(T::from_sample(0));
        self.rendered.fetch_add(count as u64, Ordering::Relaxed);
        self.signal.fetch_add(signal, Ordering::Relaxed);
        self.volume
            .store((peak as u32 * 100 / 10000).min(100), Ordering::Relaxed);
        self.ticks.fetch_add(1, Ordering::Relaxed);
    }
}

fn input<T: SizedSample>(
    dev: &Device,
    c: &StreamConfig,
    tx: SyncSender<Frame>,
    out: Arc<Playback>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let ch = c.channels as usize;
    let mut sink = Sink::new(c.sample_rate.0, tx);
    dev.build_input_stream(
        c,
        move |data: &[T], _| {
            for samples in data.chunks_exact(ch) {
                sink.push(samples.iter().map(|&s| s.to_sample::<f32>()).sum::<f32>() / ch as f32)
            }
        },
        move |_| out.failed.store(true, Ordering::Relaxed),
        None,
    )
    .map_err(|e| format!("录音设备启动失败 · {e}"))
}
fn output<T: SizedSample + FromSample<i16>>(
    dev: &Device,
    c: &StreamConfig,
    tx: SyncSender<Frame>,
    out: Arc<Playback>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let ch = c.channels as usize;
    let mut sink = Sink::new(c.sample_rate.0, tx);
    let failed = out.clone();
    dev.build_output_stream(
        c,
        move |data: &mut [T], _| {
            out.render(data, ch);
            for frame in data.chunks_exact(ch) {
                sink.push(frame[0].to_sample::<f32>());
            }
        },
        move |_| failed.failed.store(true, Ordering::Relaxed),
        None,
    )
    .map_err(|e| format!("扬声器启动失败 · {e}"))
}
fn device<P: Profile>(input: bool) -> Result<Device> {
    let host = cpal::default_host();
    let key = if input { P::INPUT } else { P::OUTPUT };
    if let Ok(name) = std::env::var(key) {
        let all = if input {
            host.input_devices()
        } else {
            host.output_devices()
        }
        .map_err(|e| e.to_string())?;
        return all
            .into_iter()
            .find(|d| d.name().ok().as_ref() == Some(&name))
            .ok_or(format!("{key} 指定的设备不可用"));
    }
    if input {
        host.default_input_device().ok_or("没有默认麦克风".into())
    } else {
        host.default_output_device().ok_or("没有默认扬声器".into())
    }
}
pub fn devices() -> Result<()> {
    let host = cpal::default_host();
    for (name, list) in [
        ("输入", host.input_devices()),
        ("输出", host.output_devices()),
    ] {
        for d in list.map_err(|e| e.to_string())? {
            println!("{name}  {}", d.name().unwrap_or_default())
        }
    }
    Ok(())
}

pub struct Audio<P: Profile> {
    profile: std::marker::PhantomData<fn() -> P>,
    _streams: Vec<Stream>,
    rx: Receiver<Frame>,
    out: Arc<Playback>,
    rate: u32,
    ticks: u32,
    seen: Instant,
    last: Instant,
}
fn processor() -> sonora::AudioProcessing {
    sonora::AudioProcessing::builder()
        .config(sonora::Config {
            echo_canceller: Some(Default::default()),
            noise_suppression: Some(Default::default()),
            ..Default::default()
        })
        .capture_config(sonora::StreamConfig::new(RATE, 1))
        .render_config(sonora::StreamConfig::new(RATE, 1))
        .build()
}
fn clean(apm: &mut sonora::AudioProcessing, mut mic: Frame, reference: &Frame) -> Result<Frame> {
    for (r, m) in reference
        .as_chunks::<160>()
        .0
        .iter()
        .zip(mic.as_chunks_mut::<160>().0)
    {
        let mut tmp = [0; 160];
        apm.process_render_i16(r, &mut tmp)
            .map_err(|e| e.to_string())?;
        apm.process_capture_i16(m, &mut tmp)
            .map_err(|e| e.to_string())?;
        m.copy_from_slice(&tmp);
    }
    Ok(mic)
}
macro_rules! build_stream {
    ($fun:ident, $dev:ident, $cfg:ident, $tx:ident, $out:expr) => {{
        let cfg = $cfg.config();
        match $cfg.sample_format() {
            SampleFormat::F32 => $fun::<f32>(&$dev, &cfg, $tx, $out.clone())?,
            SampleFormat::I16 => $fun::<i16>(&$dev, &cfg, $tx, $out.clone())?,
            SampleFormat::U16 => $fun::<u16>(&$dev, &cfg, $tx, $out.clone())?,
            SampleFormat::I32 => $fun::<i32>(&$dev, &cfg, $tx, $out.clone())?,
            SampleFormat::F64 => $fun::<f64>(&$dev, &cfg, $tx, $out.clone())?,
            other => return Err(format!("不支持的音频设备格式 {other:?}")),
        }
    }};
}
impl<P: Profile> Audio<P> {
    pub fn open() -> Result<Self> {
        Self::open_filtered(Speaker::from_env::<P>()?)
    }
    /// Notifications outside a voice session must never start a microphone.
    pub fn output_only() -> Result<Self> {
        let audio = Self::prepare_output()?;
        audio.play_output()?;
        Ok(audio)
    }
    fn play_output(&self) -> Result<()> {
        self._streams
            .first()
            .ok_or("没有扬声器输出流")?
            .play()
            .map_err(|e| e.to_string())
    }
    fn prepare_output() -> Result<Self> {
        let speaker = device::<P>(false)?;
        let b = speaker
            .default_output_config()
            .map_err(|e| format!("无法打开扬声器 · {e}"))?;
        let out = Arc::new(Playback::default());
        let (rt, rr) = sync_channel(32);
        let play = build_stream!(output, speaker, b, rt, out);
        Ok(Self {
            profile: std::marker::PhantomData,
            _streams: vec![play],
            rx: rr,
            out,
            rate: b.sample_rate().0,
            ticks: 0,
            seen: Instant::now(),
            last: Instant::now(),
        })
    }
    pub fn open_filtered(mut speaker_gate: Option<Speaker>) -> Result<Self> {
        let mic = device::<P>(true)?;
        let a = mic
            .default_input_config()
            .map_err(|e| format!("无法打开麦克风 · {e}"))?;
        let mut audio = Self::prepare_output()?;
        let (mt, mr) = sync_channel(32);
        let record = build_stream!(input, mic, a, mt, audio.out);
        // Build both devices before starting either clock. Otherwise ALSA
        // can queue stale render references while CPAL opens the microphone.
        audio.play_output()?;
        audio.clear_input();
        record.play().map_err(|e| e.to_string())?;
        audio._streams.push(record);
        let (tx, rx) = sync_channel(CAPTURE_FRAMES);
        let rr = std::mem::replace(&mut audio.rx, rx);
        let levels = audio.out.clone();
        std::thread::spawn(move || {
            let mut apm = processor();
            let mut meter = Meter::default();
            while let Ok(m) = mr.recv() {
                meter.observe(&m, &levels);
                let reference = rr.try_recv().unwrap_or([0; 320]);
                let Ok(mut frame) = clean(&mut apm, m, &reference) else {
                    break;
                };
                if let Some(gate) = &mut speaker_gate {
                    match gate.filter(frame) {
                        Ok(filtered) => frame = filtered,
                        Err(e) => {
                            eprintln!("声纹验证失败 · {e}");
                            break;
                        }
                    }
                }
                if matches!(
                    tx.try_send(frame),
                    Err(std::sync::mpsc::TrySendError::Disconnected(_))
                ) {
                    break;
                }
            }
        });
        audio.clear_input();
        audio.seen = Instant::now();
        Ok(audio)
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn parked(rate: u32) -> Self {
        Self {
            profile: std::marker::PhantomData,
            _streams: vec![],
            rx: sync_channel(1).1,
            out: Arc::default(),
            rate,
            ticks: 0,
            seen: Instant::now(),
            last: Instant::now(),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulated(pcm: Vec<i16>) -> (Self, Arc<AtomicU32>) {
        Self::simulated_at(pcm, Duration::from_millis(2))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulated_at(pcm: Vec<i16>, step: Duration) -> (Self, Arc<AtomicU32>) {
        let (tx, rx) = sync_channel(4);
        let out = Arc::new(Playback::default());
        let played = Arc::new(AtomicU32::new(0));
        let speaker = out.clone();
        let count = played.clone();
        std::thread::spawn(move || {
            let frames = pcm.as_chunks::<320>().0;
            for i in 0..3000 {
                if tx.send(frames.get(i).copied().unwrap_or([0; 320])).is_err() {
                    break;
                }
                let mut q = speaker.queue.lock().unwrap();
                let n = q.len().min(480);
                q.drain(..n);
                count.fetch_add(n as u32, Ordering::Relaxed);
                drop(q);
                speaker.ticks.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(step);
            }
        });
        (
            Self {
                profile: std::marker::PhantomData,
                _streams: vec![],
                rx,
                out,
                rate: 24000,
                ticks: 0,
                seen: Instant::now(),
                last: Instant::now(),
            },
            played,
        )
    }
    pub fn read(&mut self) -> Result<Option<Frame>> {
        let ticks = self.out.ticks.load(Ordering::Relaxed);
        if ticks != self.ticks {
            self.seen = Instant::now();
            self.ticks = ticks;
        }
        if self.out.failed.load(Ordering::Relaxed) || self.seen.elapsed().as_secs() > 2 {
            return Err("音频设备已断开".into());
        }
        match self.rx.try_recv() {
            Ok(f) => {
                self.last = Instant::now();
                Ok(Some(f))
            }
            Err(std::sync::mpsc::TryRecvError::Empty)
                if self.last.elapsed() < Duration::from_secs(3) =>
            {
                Ok(None)
            }
            _ => Err("麦克风输入中断".into()),
        }
    }
    pub fn levels(&self) -> Levels {
        let ms =
            |counter: &AtomicU64| counter.load(Ordering::Relaxed) * 1000 / u64::from(self.rate);
        Levels {
            streak: self.out.streak.load(Ordering::Acquire),
            raw_peak: self.out.raw_peak.load(Ordering::Relaxed),
            rendered_ms: ms(&self.out.rendered),
            signal_ms: ms(&self.out.signal),
        }
    }
    pub fn release_device(&mut self) -> u32 {
        // Stop queuing sound before either stream is closed. Some USB devices
        // cannot pause, so closing must not depend on successful pause calls.
        self.stop();
        for stream in &self._streams {
            let _ = stream.pause();
        }
        // Playback was still running during the observed capture-close stall.
        // Retire it first, and never attempt another device open in this worker.
        for stream in self._streams.drain(..) {
            drop(stream);
        }
        self.rate
    }
    pub fn restore_reply(&self, mut pending: VecDeque<i16>, rate: u32) -> Result<()> {
        if rate == self.rate {
            self.resume_reply(pending);
            Ok(())
        } else {
            self.enqueue(pending.make_contiguous(), rate)
        }
    }
    pub fn clear_input(&mut self) {
        // Drop at most one full backlog. A producer can continuously refill it.
        for _ in self.rx.try_iter().take(CAPTURE_FRAMES) {}
        self.last = Instant::now();
    }
    pub fn stop(&self) {
        self.out.queue.lock().unwrap().clear();
        self.out.volume.store(0, Ordering::Relaxed);
    }
    // Both operations run on the voice thread. Move the queue without
    // cloning it, so a false interruption resumes at the exact next sample.
    pub fn pause_reply(&self) -> VecDeque<i16> {
        std::mem::take(&mut *self.out.queue.lock().unwrap())
    }
    pub fn resume_reply(&self, pending: VecDeque<i16>) {
        let mut queue = self.out.queue.lock().unwrap();
        if queue.is_empty() {
            *queue = pending;
        }
    }
    pub fn can_prefetch(&self) -> bool {
        self.out.queue.lock().unwrap().len() <= self.rate as usize * 4
    }
    pub fn playing(&self) -> bool {
        !self.out.queue.lock().unwrap().is_empty()
    }
    pub fn level(&self) -> u32 {
        self.out.volume.load(Ordering::Relaxed)
    }
    pub fn enqueue(&self, pcm: &[i16], rate: u32) -> Result<()> {
        let hz = self.rate as usize;
        if rate == 0 || hz == 0 {
            return Err("采样率不能为零".into());
        }
        let n = pcm.len().checked_mul(hz).ok_or("播放队列积压")? / rate as usize;
        if n > hz * 120 {
            return Err("播放队列积压".into());
        }
        let data = (0..n)
            .map(|i| {
                let x = i * rate as usize;
                let j = x / hz;
                let a = pcm[j] as f32;
                let b = *pcm.get(j + 1).unwrap_or(&pcm[j]) as f32;
                (a + (b - a) * ((x % hz) as f32 / hz as f32)) as i16
            })
            .collect::<Vec<_>>();
        let mut q = self.out.queue.lock().unwrap();
        if q.len() + n > hz * 120 {
            return Err("播放队列积压".into());
        }
        q.extend(data);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_never_waits_for_the_writer_or_discards_unplayed_samples() {
        let out = Playback::default();
        let mut queue = out.queue.lock().unwrap();
        queue.extend([i16::MIN, 6000, -7]);
        let mut data = [9i16; 4];
        out.render(&mut data, 2);
        assert_eq!(data, [0; 4]);
        assert_eq!(queue.len(), 3);
        drop(queue);
        out.render(&mut data, 2);
        assert_eq!(data, [i16::MIN, i16::MIN, 6000, 6000]);
        assert_eq!(out.volume.load(Ordering::Relaxed), 100);
        let mut tail = [0u16; 4];
        out.render(&mut tail, 2);
        assert_eq!(tail, [32761, 32761, 32768, 32768]);
        assert_eq!(out.rendered.load(Ordering::Relaxed), 3);
        assert_eq!(out.signal.load(Ordering::Relaxed), 2);
        assert!(out.queue.lock().unwrap().is_empty());
    }
    #[test]
    fn raw_meter_distinguishes_stuck_input_from_mute_speech_and_short_dips() {
        let out = Playback::default();
        let mut meter = Meter::default();
        let mut measure = |sample, frames| {
            for _ in 0..frames {
                meter.observe(&[sample; 320], &out);
            }
            out.streak.load(Ordering::Relaxed)
        };
        assert_eq!(measure(0, 250), 0);
        assert_eq!(measure(5, 149), -5);
        assert_eq!(measure(5, 1), -6);
        assert_eq!(measure(80, 1), -6);
        assert_eq!(measure(5, 24), 1);
        assert_eq!(measure(25, 225), 10);
        assert_eq!(measure(0, 25), 0);
    }
    #[test]
    fn wave_roundtrip() {
        let src: Vec<i16> = (-3200..3200).collect();
        assert_eq!(decode(wav(&src)).unwrap(), (src, 16000));
        assert!(decode(vec![1, 2, 3]).is_err());
    }
    #[test]
    fn invalid_playback_never_changes_the_queue() {
        let audio = Audio::<crate::TestProfile>::parked(24000);
        assert!(audio.enqueue(&[0; 16], 0).is_err());
        assert!(audio.enqueue(&[0; 121], 1).is_err());
        assert!(!audio.playing());
    }
    #[test]
    fn device_clock() {
        for hz in [44100, 48000, 16000, 96000] {
            let (tx, rx) = sync_channel(51);
            let mut sink = Sink::new(hz, tx);
            for _ in 0..hz {
                sink.push(0.1)
            }
            assert_eq!(rx.try_iter().count(), 50);
        }
        let mut apm = processor();
        for _ in 0..50 {
            assert_eq!(clean(&mut apm, [0; 320], &[0; 320]).unwrap(), [0; 320]);
        }
    }
}
