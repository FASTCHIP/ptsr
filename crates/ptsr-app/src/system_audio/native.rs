//! Windows desktop only. Discovery holds the actual CPAL device, never an
//! index/name to look up again. No stream is constructed during discovery.
use super::{AudioDevices, AudioFailure, Direction, PlaybackCallback, Port};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, StreamConfig, SupportedStreamConfigRange};
use std::sync::Arc;

pub(crate) fn discover() -> AudioDevices {
    let mut routes = AudioDevices::default();
    let Ok(devices) = cpal::default_host().devices() else {
        return routes;
    };
    for device in devices {
        let Ok(label) = device.name() else {
            continue;
        };
        let device = Arc::new(device);
        if let Ok(configs) = device.supported_output_configs() {
            let speaker = device.clone();
            register(
                &mut routes,
                &label,
                Direction::Playback,
                configs,
                move |config, io, fail| build(&speaker, config, io, fail),
            );
        }
        if let Ok(configs) = device.supported_input_configs() {
            register(
                &mut routes,
                &label,
                Direction::Capture,
                configs,
                move |config, io, fail| build(&device, config, io, fail),
            );
        }
    }
    routes
}

type Input = Box<dyn FnMut(&[f32]) + Send>;

enum Io {
    Render(PlaybackCallback),
    Record(Input),
}

fn build(
    device: &cpal::Device,
    config: &StreamConfig,
    io: Io,
    fail: AudioFailure,
) -> Option<cpal::Stream> {
    match io {
        Io::Render(render) => {
            device.build_output_stream(config, move |data, _| render(data), move |_| fail(), None)
        }
        Io::Record(mut record) => {
            device.build_input_stream(config, move |data, _| record(data), move |_| fail(), None)
        }
    }
    .ok()
}

// Only advertise configurations with an exact PCM path to the endpoint.
fn choose(
    direction: Direction,
    configs: impl Iterator<Item = SupportedStreamConfigRange>,
) -> Option<StreamConfig> {
    let mut best = None;
    for range in configs.filter(|r| r.sample_format() == SampleFormat::F32) {
        let supports = |hz| range.min_sample_rate().0 <= hz && hz <= range.max_sample_rate().0;
        let (priority, hz) = match (direction, range.channels()) {
            (Direction::Capture, 1) if supports(16_000) => (0, 16_000),
            (Direction::Capture, 1) if supports(48_000) => (1, 48_000),
            (_, 2) if supports(48_000) => (2, 48_000),
            _ => continue,
        };
        if best.as_ref().is_none_or(|(rank, _)| priority < *rank) {
            best = Some((
                priority,
                range.try_with_sample_rate(SampleRate(hz))?.config(),
            ));
        }
    }
    best.map(|(_, config)| config)
}

fn callbacks(port: Arc<Port>, config: &StreamConfig) -> Io {
    if port.direction() == Direction::Playback {
        return Io::Render(Box::new(move |data| port.render(data)));
    }
    if config.channels == 1 && config.sample_rate == SampleRate(48_000) {
        // Duplicate mono into the existing 3:1 converter. Allocate once on the
        // owner thread, not in the callback; reject oversized blocks whole.
        let mut stereo = vec![0.0; port.capacity() * 6];
        return Io::Record(Box::new(move |data| {
            if data.len() > stereo.len() / 2 || !port.callbacks_ready() {
                return;
            }
            let block = &mut stereo[..data.len() * 2];
            for (pair, sample) in block.as_chunks_mut::<2>().0.iter_mut().zip(data) {
                pair.fill(*sample);
            }
            port.record_stereo_48k(block);
            block.fill(0.0);
        }));
    }
    let record = if config.channels == 1 {
        Port::record
    } else {
        Port::record_stereo_48k
    };
    Io::Record(Box::new(move |data| {
        record(&port, data);
    }))
}

struct Playing<S: StreamTrait>(S);

impl<S: StreamTrait> Drop for Playing<S> {
    fn drop(&mut self) {
        // Drop still releases the handle if a disconnected device cannot pause.
        let _ = self.0.pause();
    }
}

fn register<S: StreamTrait + 'static>(
    routes: &mut AudioDevices,
    label: &str,
    direction: Direction,
    configs: impl Iterator<Item = SupportedStreamConfigRange>,
    build: impl Fn(&StreamConfig, Io, AudioFailure) -> Option<S> + Send + Sync + 'static,
) {
    let Some(config) = choose(direction, configs) else {
        return;
    };
    let build = Arc::new(build);
    routes.register(
        direction,
        label,
        Arc::new(move |port| {
            let config = config.clone();
            let build = build.clone();
            port.spawn_owner(move |port| {
                let failed = port.clone();
                let io = callbacks(port.clone(), &config);
                if !port.active() {
                    return None;
                }
                let stream = build(&config, io, Box::new(move || failed.fail()))?;
                if !port.active() {
                    return None;
                }
                stream.play().ok()?;
                Some(Playing(stream))
            })
            .is_some()
        }),
    );
}

#[cfg(test)]
mod tests;
