//! PlutoSDR stream adapter for the optional hardware backend
//!
//! SoapySDR supplies one complex float stream at 500 kS/s
//! The driver settings and actual sample rate are checked before streaming
//! because modem timing and the capture frequency axes depend on that rate
//! The receive path signals overflow or corruption as a gap in the IQ stream
//!
//! Transmit uses the minimum driver gain and checks the requested repeat
//! count and airtime before opening the stream
//! Writes follow the stream transfer size and account for partial writes
//! A burst counts toward transmit progress once the driver accepts all
//! its samples

use crate::work::{Event, Pipeline, Radio, Result, Worker};
use num_complex::Complex32;
use rust_sdr_lab::{
    modem::{self, Mode, RADIO_RATE},
    packet::{self, Message},
};
use soapysdr::{Device, Direction, ErrorCode, Format, Range};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const CHANNEL: usize = 0;
const TIMEOUT_US: i64 = 100_000;

fn check_range(name: &str, value: f64, ranges: &[Range]) -> Result<()> {
    if value.is_finite()
        && ranges
            .iter()
            .any(|r| (r.minimum..=r.maximum).contains(&value))
    {
        return Ok(());
    }
    Err(format!("{name} {value} is outside driver ranges {ranges:?}").into())
}

fn setup(radio: &Radio, direction: Direction) -> Result<Device> {
    let device = Device::new(radio.device.as_str())?;
    if device.num_channels(direction)? == 0
        || !device
            .stream_formats(direction, CHANNEL)?
            .contains(&Format::CF32)
    {
        return Err("The selected device requires a channel supporting CF32".into());
    }
    let gain = device.gain_range(direction, CHANNEL)?;
    if direction == Direction::Tx {
        device.set_gain(direction, CHANNEL, gain.minimum)?;
    } else {
        check_range("RX gain (dB)", radio.gain, &[gain])?;
        if device.has_gain_mode(direction, CHANNEL)? {
            device.set_gain_mode(direction, CHANNEL, false)?;
        }
        device.set_gain(direction, CHANNEL, radio.gain)?;
    }
    let rate = f64::from(RADIO_RATE);
    check_range(
        "Sample rate (Hz)",
        rate,
        &device.get_sample_rate_range(direction, CHANNEL)?,
    )?;
    check_range(
        "Center frequency (Hz)",
        radio.center,
        &device.frequency_range(direction, CHANNEL)?,
    )?;
    check_range(
        "Radio bandwidth (Hz)",
        radio.bandwidth,
        &device.bandwidth_range(direction, CHANNEL)?,
    )?;
    device.set_sample_rate(direction, CHANNEL, rate)?;
    device.set_bandwidth(direction, CHANNEL, radio.bandwidth)?;
    device.set_frequency(direction, CHANNEL, radio.center, ())?;
    let actual_rate = device.sample_rate(direction, CHANNEL)?;
    if (actual_rate - rate).abs() > 0.5 {
        return Err(format!("Driver set {actual_rate} Hz instead of {rate} Hz").into());
    }
    if direction == Direction::Tx {
        device.set_gain(direction, CHANNEL, gain.minimum)?;
    }
    Ok(device)
}

impl Worker {
    pub fn discover(&self) -> Result<String> {
        let devices: Vec<_> = soapysdr::enumerate("driver=plutosdr")?
            .iter()
            .map(String::from)
            .collect();
        let count = devices.len();
        self.events.send(Event::Devices(devices))?;
        Ok(if count == 0 {
            "No PlutoSDR found".into()
        } else {
            format!("Found {count} PlutoSDR device(s)")
        })
    }

    pub fn receive(&self, radio: Radio, record: Option<PathBuf>) -> Result<String> {
        let device = setup(&radio, Direction::Rx)?;
        let center = device.frequency(Direction::Rx, CHANNEL)?;
        let mut pipeline = Pipeline::new(self, RADIO_RATE, center, true, record)?;
        let mut stream = device.rx_stream::<Complex32>(&[CHANNEL])?;
        let mut buffer = vec![Complex32::default(); stream.mtu()?.clamp(256, 16384)];
        if self.stopped() {
            return Ok(String::new());
        }
        stream.activate(None)?;
        let result = (|| -> Result<()> {
            let mut last_data = Instant::now();
            while !self.stopped() {
                match stream.read(&mut [&mut buffer], TIMEOUT_US) {
                    Ok(n) if n > 0 => {
                        last_data = Instant::now();
                        pipeline.push(&buffer[..n])?;
                    }
                    Ok(_) => {}
                    Err(err) if err.code == ErrorCode::Timeout => {}
                    Err(err) if matches!(err.code, ErrorCode::Overflow | ErrorCode::Corruption) => {
                        pipeline.discontinuity()
                    }
                    Err(err) => return Err(err.into()),
                }
                if last_data.elapsed() > Duration::from_secs(3) {
                    return Err("No IQ from PlutoSDR for 3 seconds. Check the connection.".into());
                }
            }
            Ok(())
        })();
        let deactivated = stream.deactivate(None);
        pipeline.finish()?;
        result?;
        deactivated?;
        Ok("RX stream closed".into())
    }

    pub fn transmit(&self, radio: Radio, message: Message, repeats: u8) -> Result<String> {
        let frames = packet::frames(&message, rand::random())?;
        let total = frames.len() * usize::from(repeats);
        // Leave 5 ms for the SX1278 to empty its FIFO and start recieving again
        let gap = if self.mode == Mode::Fsk {
            RADIO_RATE as usize / 200
        } else {
            0
        };
        let burst_samples = self.mode.burst_samples(RADIO_RATE) + gap;
        let airtime = total as f64 * burst_samples as f64 / f64::from(RADIO_RATE);
        if !(1..=3).contains(&repeats) || airtime > 10. {
            return Err(format!(
                "Requested airtime is {airtime:.2} s. Limit is 10 s and three passes."
            )
            .into());
        }
        let device = setup(&radio, Direction::Tx)?;
        let gain = device.gain(Direction::Tx, CHANNEL)?;
        let mut stream = device.tx_stream::<Complex32>(&[CHANNEL])?;
        let mtu = stream.mtu()?.clamp(1, 16384);
        if self.stopped() {
            return Ok(String::new());
        }
        stream.activate(None)?;
        let result = (|| -> Result<usize> {
            let started = Instant::now();
            let mut sent = 0;
            let mut status_supported = true;
            for frame in frames.iter().cycle().take(total) {
                let mut burst = modem::modulate(self.mode, frame, RADIO_RATE);
                for sample in &mut burst {
                    *sample *= 0.25;
                }
                burst.resize(burst_samples, Complex32::default());
                let mut offset = 0;
                let mut empty_writes = 0;
                while offset < burst.len() {
                    if self.stopped() {
                        return Ok(sent);
                    }
                    if started.elapsed() > Duration::from_secs(15) {
                        return Err("TX stream exceeded its 15 s deadline".into());
                    }
                    let last = sent + 1 == total && offset + 1 == burst.len();
                    let limit = if sent + 1 == total && !last {
                        burst.len() - 1
                    } else {
                        burst.len()
                    };
                    let end = (offset + mtu).min(limit);
                    match stream.write(&[&burst[offset..end]], None, last, TIMEOUT_US) {
                        Ok(n) if n > 0 => {
                            offset += n;
                            empty_writes = 0;
                        }
                        Ok(_) => empty_writes += 1,
                        Err(err) if err.code == ErrorCode::Timeout => empty_writes += 1,
                        Err(err) => return Err(err.into()),
                    }
                    if empty_writes >= 3 {
                        return Err("TX timed out on three consecutive writes".into());
                    }
                }
                if status_supported && let Err(err) = stream.read_status(&mut 0, &mut 0, &mut 0, 0)
                {
                    match err.code {
                        ErrorCode::NotSupported => status_supported = false,
                        ErrorCode::Timeout => {}
                        _ => return Err(err.into()),
                    }
                }
                sent += 1;
                let _ = self.events.try_send(Event::Progress(sent, total));
            }
            Ok(sent)
        })();
        let deactivated = stream.deactivate(None);
        let sent = result?;
        deactivated?;
        self.events.send(Event::Progress(sent, total))?;
        Ok(format!(
            "TX stream closed · {sent} bursts written · TX gain {gain:.1} dB · no RX confirmation"
        ))
    }
}
