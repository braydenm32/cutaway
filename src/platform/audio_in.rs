//! Audio interfaces and microphones (via cpal): CoreAudio on macOS;
//! Windows audio (WASAPI) and, in builds with the `asio` feature, ASIO
//! drivers on Windows.

use crate::devices::DeviceInfo;
use crate::engine::sources::AudioStarted;
use crate::media::{clock, AudioBlock, NS_PER_SEC};
use crate::platform::AudioSink;
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "Unknown input".into())
}

/// The audio systems to look in, with the prefix their devices' names get
/// in Cutaway, and whether they stamp audio with the host clock.
pub(crate) fn hosts() -> Vec<(cpal::Host, &'static str, bool)> {
    #[allow(unused_mut)]
    let mut v = vec![(cpal::default_host(), "", true)];
    // ASIO drivers keep their own time: their audio is stamped on arrival.
    #[cfg(all(windows, feature = "asio"))]
    if let Ok(h) = cpal::host_from_id(cpal::HostId::Asio) {
        v.push((h, "ASIO: ", false));
    }
    v
}

/// Every input, named as Cutaway lists it (inputs with the same name
/// numbered, as `devices::list` does), with the device itself and whether
/// its system stamps audio with the host clock.
fn inputs() -> Vec<(cpal::Device, DeviceInfo, bool)> {
    let mut out = Vec::new();
    for (host, prefix, host_time) in hosts() {
        let Ok(devices) = host.input_devices() else { continue };
        out.extend(devices.filter_map(|d| {
            let name = format!("{prefix}{}", device_name(&d));
            let max_channels = d.supported_input_configs().ok()?.map(|c| c.channels() as u32).max().unwrap_or(0);
            if max_channels == 0 {
                return None;
            }
            let rate = d.default_input_config().map(|c| c.sample_rate()).unwrap_or(48_000);
            // The system's own ID (CoreAudio's device UID, the Windows
            // endpoint ID), which tells identical devices apart; the name
            // where there isn't one.
            let id = d.id().map(|i| i.to_string()).unwrap_or_else(|_| name.clone());
            let info = DeviceInfo { summary: format!("{max_channels} in · {} kHz", rate as f64 / 1000.0), id, name, max_channels, rate, modes: Vec::new() };
            Some((d, info, host_time))
        }));
    }
    let mut infos: Vec<DeviceInfo> = out.iter().map(|o| o.1.clone()).collect();
    crate::devices::number_alike(&mut infos);
    for (o, info) in out.iter_mut().zip(infos) {
        o.1 = info;
    }
    out
}

pub fn list_audio_devices() -> Vec<DeviceInfo> {
    inputs().into_iter().map(|(_, info, _)| info).collect()
}

/// The sample format to open a stream in: f32 when the device offers it at
/// this rate (CoreAudio and Windows audio always do), otherwise the
/// device's own format. ASIO drivers only take their native format,
/// usually 32-bit integer, and refuse a stream asked for in anything else.
pub(crate) fn stream_format<I: Iterator<Item = cpal::SupportedStreamConfigRange>>(configs: I, rate: u32, native: cpal::SampleFormat) -> cpal::SampleFormat {
    let mut configs = configs;
    if configs.any(|c| c.sample_format() == cpal::SampleFormat::F32 && c.min_sample_rate() <= rate && c.max_sample_rate() >= rate) {
        cpal::SampleFormat::F32
    } else {
        native
    }
}

/// Builds an input stream in `format` and hands `data` the samples as f32.
pub(crate) fn build_input_f32<D, E>(device: &cpal::Device, config: cpal::StreamConfig, format: cpal::SampleFormat, data: D, error: E) -> Result<cpal::Stream>
where
    D: FnMut(&[f32], &cpal::InputCallbackInfo) + Send + 'static,
    E: FnMut(cpal::Error) + Send + 'static,
{
    fn typed<T, D, E>(device: &cpal::Device, config: cpal::StreamConfig, mut data: D, error: E) -> Result<cpal::Stream>
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
        D: FnMut(&[f32], &cpal::InputCallbackInfo) + Send + 'static,
        E: FnMut(cpal::Error) + Send + 'static,
    {
        let mut buf: Vec<f32> = Vec::new();
        let stream = device.build_input_stream::<T, _, _>(
            config,
            move |input: &[T], info: &cpal::InputCallbackInfo| {
                buf.clear();
                buf.extend(input.iter().map(|&s| <f32 as cpal::FromSample<T>>::from_sample_(s)));
                data(&buf, info);
            },
            error,
            None,
        )?;
        Ok(stream)
    }
    use cpal::SampleFormat as F;
    match format {
        F::F32 => Ok(device.build_input_stream::<f32, _, _>(config, data, error, None)?),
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

/// Keeps the input running; the stream lives on its own thread (CoreAudio
/// streams must be dropped where they were made).
struct InputRunning {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for InputRunning {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

pub fn open_audio_input(dev: Option<&DeviceInfo>, channels: u32, sink: AudioSink) -> Result<AudioStarted> {
    #[cfg(target_os = "macos")]
    super::macos::check_microphone_access()?;
    let wanted = dev.map(|d| (d.id.clone(), d.name.clone()));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Result<(String, u32, u16)>>();
    let stop2 = stop.clone();
    let thread = std::thread::Builder::new().name("audio input".into()).spawn(move || {
        let start = || -> Result<(cpal::Stream, String, u32, u16)> {
            let (device, name, host_time) = match &wanted {
                // By its ID (inputs with the same name have their own), else
                // by its name as listed.
                Some((id, name)) => {
                    let mut all = inputs();
                    let at = all.iter().position(|(_, info, _)| info.id == *id).or_else(|| all.iter().position(|(_, info, _)| info.name == *name));
                    let (d, _, host_time) = at.map(|i| all.swap_remove(i)).ok_or_else(|| anyhow!("{name} is no longer connected"))?;
                    (d, name.clone(), host_time)
                }
                None => {
                    let d = cpal::default_host().default_input_device().ok_or_else(|| anyhow!("there's no default audio input"))?;
                    let n = device_name(&d);
                    (d, n, true)
                }
            };
            let base = device.default_input_config()?;
            let rate = base.sample_rate();
            // Capture every channel the device has; keep the ones asked for.
            let dev_channels = device
                .supported_input_configs()?
                .filter(|c| c.min_sample_rate() <= rate && c.max_sample_rate() >= rate)
                .map(|c| c.channels())
                .max()
                .unwrap_or(base.channels());
            let keep = (channels.max(1) as u16).min(dev_channels);
            let config = cpal::StreamConfig { channels: dev_channels, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
            let ch = dev_channels as usize;
            let k = keep as usize;
            let format = stream_format(device.supported_input_configs()?, rate, base.sample_format());
            let stream = build_input_f32(
                &device,
                config,
                format,
                move |data: &[f32], info: &cpal::InputCallbackInfo| {
                    let frames = data.len() / ch;
                    // CoreAudio and WASAPI stamp input with host time, the
                    // same clock as everything else; ASIO audio is stamped
                    // as it arrives (the mixer smooths the jitter).
                    let now = clock::now();
                    let arrival = now - frames as i64 * NS_PER_SEC / rate as i64;
                    let mut pts = if host_time { info.timestamp().capture.as_nanos() as i64 } else { arrival };
                    if (pts - now).abs() > 5 * NS_PER_SEC {
                        pts = arrival;
                    }
                    let samples = if k == ch {
                        data.to_vec()
                    } else {
                        let mut v = Vec::with_capacity(frames * k);
                        for f in data.chunks_exact(ch) {
                            v.extend_from_slice(&f[..k]);
                        }
                        v
                    };
                    sink(AudioBlock { pts, rate, channels: k as u16, samples });
                },
                |e| eprintln!("audio input: {e}"),
            )?;
            stream.play()?;
            Ok((stream, name, rate, keep))
        };
        match start() {
            Ok((stream, name, rate, keep)) => {
                let _ = tx.send(Ok((name, rate, keep)));
                while !stop2.load(Ordering::Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(500));
                }
                drop(stream);
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        }
    })?;
    let (name, rate, keep) = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| {
            // Don't let it start capturing later with nothing to stop it.
            stop.store(true, Ordering::Relaxed);
            anyhow!("the audio device didn't start")
        })??;
    Ok(AudioStarted { running: Box::new(InputRunning { stop, thread: Some(thread) }), description: name, rate, channels: keep })
}
