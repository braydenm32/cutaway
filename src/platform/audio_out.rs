//! Audio outputs (via cpal): headphones, presenters' feeds, mix-minus
//! returns. CoreAudio on macOS; Windows audio (WASAPI) and ASIO on Windows.
//! This opens the devices; what plays on them, and getting one back that
//! went, is in `audio_play`.

use super::audio_in::{hosts, stream_format};
use super::audio_play::{self, Fill, Opened, Opener, Playing, Pulse};
use crate::devices::DeviceInfo;
use crate::media::AudioBlock;
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::Receiver;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "Unknown output".into())
}

pub fn list_output_devices() -> Vec<DeviceInfo> {
    let mut out = Vec::new();
    for (host, prefix, _) in hosts() {
        let Ok(devices) = host.output_devices() else { continue };
        out.extend(devices.filter_map(|d| {
            let name = format!("{prefix}{}", device_name(&d));
            let cfg = d.default_output_config().ok()?;
            let max_channels = d.supported_output_configs().ok().and_then(|c| c.map(|c| c.channels() as u32).max()).unwrap_or(cfg.channels() as u32);
            Some(DeviceInfo {
                summary: format!("{max_channels} out · {} kHz", cfg.sample_rate() as f64 / 1000.0),
                id: name.clone(),
                name,
                max_channels,
                rate: cfg.sample_rate(),
                modes: Vec::new(),
            })
        }));
    }
    out
}

/// Find a device by name ("" or "default" = the system output); names
/// match like inputs ("ASIO: …" for ASIO drivers), or partly (see
/// `audio_play::will_do`; `had`: the one that was open). `asio`: look
/// at the ASIO drivers too (that loads each one in turn, which isn't for
/// doing over and over while something is unplugged).
fn find_device(wanted: &str, had: Option<&str>, asio: bool) -> Result<(cpal::Device, String)> {
    if wanted.is_empty() || wanted.eq_ignore_ascii_case("default") {
        let d = cpal::default_host().default_output_device().ok_or_else(|| anyhow!("there's no default audio output"))?;
        let n = device_name(&d);
        return Ok((d, n));
    }
    let mut partial = None;
    for (host, prefix, _) in hosts() {
        if !prefix.is_empty() && !asio {
            continue;
        }
        let Ok(devices) = host.output_devices() else { continue };
        for d in devices {
            let name = format!("{prefix}{}", device_name(&d));
            match audio_play::will_do(&name, wanted, had) {
                Some(true) => return Ok((d, name)),
                Some(false) if partial.is_none() => partial = Some((d, name)),
                _ => {}
            }
        }
    }
    partial.ok_or_else(|| anyhow!("{wanted} isn't connected"))
}

/// Builds an output stream in `format`; `data` fills f32 samples, which are
/// converted to the device's format (ASIO drivers take only their own).
fn build_output_f32<D, E>(device: &cpal::Device, config: cpal::StreamConfig, format: cpal::SampleFormat, mut data: D, error: E) -> Result<cpal::Stream>
where
    D: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(cpal::Error) + Send + 'static,
{
    fn typed<T, D, E>(device: &cpal::Device, config: cpal::StreamConfig, mut data: D, error: E) -> Result<cpal::Stream>
    where
        T: cpal::SizedSample + cpal::FromSample<f32>,
        D: FnMut(&mut [f32]) + Send + 'static,
        E: FnMut(cpal::Error) + Send + 'static,
    {
        let mut buf: Vec<f32> = Vec::new();
        let stream = device.build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
                buf.clear();
                buf.resize(out.len(), 0.0);
                data(&mut buf);
                for (o, &s) in out.iter_mut().zip(buf.iter()) {
                    *o = <T as cpal::FromSample<f32>>::from_sample_(s.clamp(-1.0, 1.0));
                }
            },
            error,
            None,
        )?;
        Ok(stream)
    }
    use cpal::SampleFormat as F;
    match format {
        F::F32 => Ok(device.build_output_stream::<f32, _, _>(config, move |out: &mut [f32], _: &cpal::OutputCallbackInfo| data(out), error, None)?),
        F::F64 => typed::<f64, _, _>(device, config, data, error),
        F::I32 => typed::<i32, _, _>(device, config, data, error),
        F::I24 => typed::<cpal::I24, _, _>(device, config, data, error),
        F::I16 => typed::<i16, _, _>(device, config, data, error),
        F::I8 => typed::<i8, _, _>(device, config, data, error),
        F::U16 => typed::<u16, _, _>(device, config, data, error),
        F::U8 => typed::<u8, _, _>(device, config, data, error),
        other => Err(anyhow!("its sample format ({other}) isn't supported")),
    }
}

/// Opens `wanted` and starts it filling its buffers with `fill`.
fn open_device(wanted: &str, had: Option<&str>, asio: bool, mut fill: Fill, pulse: Arc<Pulse>) -> Result<Opened> {
    let (device, name) = find_device(wanted, had, asio)?;
    let base = device.default_output_config()?;
    let rate = base.sample_rate();
    // Every channel the device has, so any pair can be fed.
    let channels = device
        .supported_output_configs()?
        .filter(|c| c.min_sample_rate() <= rate && c.max_sample_rate() >= rate)
        .map(|c| c.channels())
        .max()
        .unwrap_or(base.channels());
    let config = cpal::StreamConfig { channels, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
    let ch = channels as usize;
    let format = stream_format(device.supported_output_configs()?, rate, base.sample_format());
    let stream = build_output_f32(
        &device,
        config,
        format,
        move |data: &mut [f32]| fill(data, ch),
        move |e: cpal::Error| {
            eprintln!("audio output: {e}");
            // Gone, or it has to be opened again (its rate changed, or the
            // system's default did: a Mac follows that by itself, but at the
            // old device's rate and channels). cpal says other things here
            // too that don't stop it (a glitch). Anything else that did stop
            // it shows as the device not taking any more sound.
            use cpal::ErrorKind as K;
            if matches!(e.kind(), K::DeviceNotAvailable | K::DeviceChanged | K::StreamInvalidated | K::HostUnavailable) {
                pulse.lose(e.to_string());
            }
        },
    )?;
    stream.play()?;
    Ok(Opened { stream: Box::new(stream), name, rate, channels: ch })
}

/// Plays 48 kHz stereo blocks from `rx` on output channels `left` and
/// `right` (1-based) of a device ("" or "default" = the system output).
/// `volume` is a linear gain (f32 bits). If the device isn't there, or
/// goes, it plays when it's back.
pub fn open_audio_output(name: &str, channels: (u32, u32), rx: Receiver<AudioBlock>, volume: Arc<AtomicU32>) -> Result<Playing> {
    let wanted = name.trim().to_string();
    audio_play::play(name, channels, rx, volume, move || -> Opener {
        // The ASIO drivers are looked at the first time, and again only for
        // a device that's one of them.
        let mut asio = true;
        let mut had: Option<String> = None;
        Box::new(move |fill, pulse| {
            let opened = open_device(&wanted, had.as_deref(), asio, fill, pulse);
            if let Ok(o) = &opened {
                had = Some(o.name.clone());
            }
            asio = wanted.to_lowercase().starts_with("asio:") || opened.as_ref().is_ok_and(|o| o.name.starts_with("ASIO: "));
            opened
        })
    })
}
