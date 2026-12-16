//! Mono PCM WAV encoding and bounded speech decoding.
use crate::audio::RATE;
use crate::Result;
use symphonia::core::{audio::SampleBuffer, errors::Error, io::MediaSourceStream, probe::Hint};

pub fn wav(pcm: &[i16]) -> Vec<u8> {
    let n = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(n as usize + 44);
    out.extend(b"RIFF");
    out.extend((n + 36).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(b"\x02\0\x10\0data");
    out.extend(n.to_le_bytes());
    out.extend(pcm.iter().flat_map(|v| v.to_le_bytes()));
    out
}
pub fn decode(bytes: Vec<u8>) -> Result<(Vec<i16>, u32)> {
    let err = |e: Error| format!("语音解码失败 · {e}");
    let stream = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            stream,
            &Default::default(),
            &Default::default(),
        )
        .map_err(err)?
        .format;
    let track = format.default_track().ok_or("找不到音频轨道")?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &Default::default())
        .map_err(err)?;
    let mut pcm = vec![];
    let mut rate = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(err(e)),
        };
        if packet.track_id() != id {
            continue;
        }
        let samples = decoder.decode(&packet).map_err(err)?;
        let spec = *samples.spec();
        let ch = spec.channels.count();
        if !(8000..=192000).contains(&spec.rate)
            || ch == 0
            || ch > 8
            || (rate != 0 && rate != spec.rate)
            || samples.capacity() > 1_000_000
        {
            return Err("音频格式异常".into());
        }
        rate = spec.rate;
        let mut buf = SampleBuffer::<i16>::new(samples.capacity() as u64, spec);
        buf.copy_interleaved_ref(samples);
        pcm.extend(
            buf.samples()
                .chunks_exact(ch)
                .map(|s| (s.iter().map(|&v| v as i32).sum::<i32>() / ch as i32) as i16),
        );
        if pcm.len() > rate as usize * 120 {
            return Err("单次语音过长".into());
        }
    }
    if pcm.is_empty() {
        return Err("没有可播放的语音".into());
    }
    Ok((pcm, rate))
}
