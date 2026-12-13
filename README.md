# Rust SDR Lab

**English** · [Русский](README.ru.md)

Rust SDR Lab is a Rust application for simulating digital radio links and analyzing signals. Send text, an image, or another file through a simulated radio channel and check whether the receiver recovers the original bytes. The plots show the signal at the receiver input and at several stages of demodulation.

The application supports continuous-phase 2-FSK, OOK, and a custom CSS waveform with SF7 and a 125 kHz bandwidth. The simulator runs without radio hardware. You can save complex I/Q samples and replay the recording in the same application. An optional build enables transmission and reception through PlutoSDR. The repository also includes firmware for an RP2040 board with an SX1278 radio and an ST7789 display.

## First experiment without hardware

Install Rust and Cargo. On Linux, the interface requires an X11 or Wayland session and OpenGL. File dialogs use a system service such as XDG Desktop Portal.

Run the application from the project directory.

```sh
cargo run --release --locked
```

1. On the **Transceiver** tab, select **Simulation** as the source and **2-FSK** as the modulation.
2. Enter a message in **Text** mode or select a file with **Open file…**. The application accepts payloads from 1 byte to 256 KiB and previews PNG and JPEG images.
3. Click **Send**.
4. Wait for **received bytes match**. The receiver has recovered the original bytes. The result appears under **Received**, where you can save a received file with **Save as…**.
5. Open **Signal Analysis** to view the I and Q samples, spectrum, spectrogram, and symbol boundaries.

![Result of a 2-FSK text transmission in the simulator](docs/screenshots/simulation-transceiver.png)

In this run, the transmitter sent the same frame twice with a 31-byte message. Both frames passed the CRC check. The reassembler counted the second copy as a duplicate and delivered the message once.

## What the project implements

Text and files share a common frame format. The transmitter splits each message into fragments, and the receiver reassembles them by index. Repeating a transmission gives the receiver another chance to pick up frames it missed on the first pass. CRC32 checks detect corruption in individual frames and in the full message.

Three modulation schemes use this frame format. The streaming demodulator keeps its state across sample blocks and finds frame boundaries from the preamble. The simulator sets noise and oscillator offsets. The receiver estimates signal parameters from the samples and the known frame structure.

The simulator, IQ file playback, and PlutoSDR feed the same receive pipeline. It computes the spectrum, passes samples to the demodulator, and forwards validated frames to the reassembler. Signal processing and I/O run on a background thread. The interface displays transmission progress, received fragments, CRC failures, duplicates, and gaps in the hardware stream.

The RP2040 firmware accepts SX1278 commands over USB, receives and reassembles FSK frames, and renders PNG or JPEG images. Exchanging frames with PlutoSDR and displaying an image received over the link remain to be verified on the bench.

## Modulation and synchronization

| Mode | Symbol encoding | Demodulator sample rate |
| --- | --- | --- |
| 2-FSK | Binary frequency-shift keying with ±12.5 kHz deviation at 15,625 symbols/s. | 500 kS/s, 32 samples per symbol |
| OOK | The carrier is on for a one and off for a zero, at 15,625 symbols/s. | 500 kS/s, 32 samples per symbol |
| CSS · SF7/BW125 | One of 128 cyclic shifts of a reference chirp. Each data symbol carries seven bits. | 125 kS/s, 128 samples per symbol |

### Continuous-phase 2-FSK

The transmitter increments its phase accumulator by `2πf/Fs` per sample, where `f` is the frequency for the current bit and `Fs` is the sample rate. When the bit changes, only the increment changes. The accumulated phase stays continuous across symbol boundaries.

At the receiver, a seven-tap binomial FIR filter smooths the samples. The frequency discriminator calculates instantaneous frequency from the phase difference between adjacent samples using `Fs × arg(r[n] × conj(r[n−1])) / (2π)`. The receiver looks for eight `55` bytes followed by the sync word `D3 91 67 B2`. The midpoint between the two estimated frequency levels gives the carrier frequency offset (CFO) and serves as the decision threshold when compensation is enabled. The demodulator averages over the middle of each symbol to limit the effect of transitions.

### OOK

The receiver measures instantaneous power as `|r[n]|²` and uses the same training sequence to find symbol boundaries. Its decision threshold is halfway between the mean power levels with the carrier on and off. During carrier-on intervals, it also estimates CFO from the phase increment for display in the interface.

### Chirp spread spectrum (CSS)

With SF7, a symbol spans 128 samples. At 125 kS/s, that is 1.024 ms. The demodulator multiplies each received symbol by the complex conjugate of the reference chirp. This operation, known as dechirping, turns a cyclic shift into a tone. The receiver uses a 128-point fast Fourier transform (FFT) and identifies the symbol from the peak location.

The preamble contains six upchirps and three downchirps. The contribution of a timing offset to the peak location changes sign with the chirp slope, which lets the receiver separate timing error from CFO. The phase difference between two upchirps gives the fractional part of the carrier offset. Sync symbols 19 and 53 resolve the cyclic ambiguity. A pilot before each group of 12 data symbols provides a reference for comparing neighboring FFT bins when residual offset spreads energy across them.

For CSS input at 500 kS/s, a 41-tap Hamming-windowed FIR filter with a design cutoff of 104 kHz precedes decimation by four. The filter bandwidth gives the chirp room for carrier offsets up to ±30 kHz before decimation. This software CSS waveform uses its own framing and synchronization. Interoperability with the SX1278 in LoRa mode requires a separate LoRa PHY implementation.

## Spectrum and demodulator plots

The spectrum and spectrogram use the sample rate of the IQ source. With CSS input from PlutoSDR, for example, the overview displays the stream at 500 kS/s, while the first data symbol plot uses samples decimated to 125 kS/s.

| Plot | What it shows |
| --- | --- |
| **Recent I/Q** | Up to 1024 recent I and Q samples and the complex signal magnitude. |
| **Windowed spectrum** | The spectrum of the highest-energy block in the latest segment, calculated with a Hann window and a 256-point FFT. The horizontal axis shows offset from the center frequency. The vertical axis shows level relative to digital full scale (dBFS), with FFT magnitude normalized by `N/2`. Absolute power measurements require calibration. |
| **Spectrogram** | Up to 72 rows, with the newest at the bottom. Each row uses the first 256 samples of the next 1024-sample block. At 500 kS/s, bins are 1.953 kHz apart and rows are 2.048 ms apart. At 125 kS/s, the corresponding values are 0.488 kHz and 8.192 ms. |
| **Instantaneous frequency** | Instantaneous frequency over the acquired preamble, with vertical markers at symbol boundaries. |
| **First CSS data chirp** | The first data chirp, samples after dechirping, the spectrum with its peak marked, and the first 24 detected symbols. |

![Spectrum and instantaneous frequency of a received 2-FSK signal](docs/screenshots/fsk-spectrum.png)

With a configured carrier offset of +12.5 kHz, the two 2-FSK frequency levels appear near 0 and +25 kHz. The receiver estimated an offset of +12,515 Hz from the preamble.

![First CSS data symbol before and after dechirping, with the FFT peak marked](docs/screenshots/css-dechirp.png)

In this example, the first received CSS symbol is zero. After carrier offset correction and dechirping, the peak falls in FFT bin zero.

## Channel model and simulation results

On the **Simulation** tab, you can set the signal-to-noise ratio (SNR) relative to an active symbol's power, CFO in hertz, sample rate offset (SRO) in parts per million (ppm), initial delay in samples, amplitude, and phase. The simulator adds independent Gaussian noise to I and Q. It models CFO by rotating the complex signal and SRO by linearly interpolating at fractional sample positions.

The screenshots use the **Oscillator mismatch** preset with 19 dB SNR, +12.5 kHz CFO, +80 ppm SRO, and **Seed** 42. For comparisons, keep the same message and seed and vary one setting at a time. For example, clear **Apply FSK/CSS CFO compensation** and compare the number of frames that pass the CRC check at the same carrier offset.

```sh
cargo test --release --locked
cargo test --release --locked measured_packet_errors_at_several_snr_values -- --nocapture
```

The [integration tests](tests/transmission.rs) cover UTF-8 text, PNG, JPEG, and arbitrary file payloads, reassembly with missing and duplicate frames, rejection of corrupted data, IQ file playback, and CSS reception after decimation. The [modem unit test](src/modem.rs) covers all 128 SF7 symbols.

The SNR sweep runs eight single-frame trials per modulation and SNR setting. The trials vary the noise sequence, initial delay, carrier offset (±30 kHz), and sample rate offset (±100 ppm). The table shows how many of the eight frames were missed or received with errors.

| Modulation | 19 dB | 12 dB | 6 dB | 0 dB |
| --- | ---: | ---: | ---: | ---: |
| 2-FSK | 0 | 0 | 0 | 8 |
| CSS | 0 | 0 | 0 | 1 |
| OOK | 0 | 0 | 0 | 8 |

These results come from a channel model with additive white Gaussian noise. The interface calculates packet error rate (PER) over all transmitted frames. It reports whether the recovered message matches the original separately because the receiver can assemble a message from fragments received on different passes.

## Data formats and IQ playback

A frame is 64 bytes long. Its 17-byte header contains the type, message ID, fragment index and count, total length, and message CRC32. The header is followed by 43 payload bytes and a 4-byte frame CRC32. If the final fragment is shorter, the remainder is zero-padded. Multibyte fields are little-endian. Bits within each byte are sent most significant first.

An IQ file starts with a 20-byte header. The first eight bytes contain the `RSDRIQ01` signature, the next four contain the sample rate (`u32`, Hz), and the last eight contain the center frequency (`f64`, Hz). I and Q pairs (`f32`) follow the header. Numeric fields and samples are little-endian. Hardware recordings store the samples that arrive and omit the positions of stream gaps.

To replay a recording, follow these steps on the **Transceiver** tab.

1. With **Simulation** selected, click **Record next RX IQ…** and choose where to save the recording.
2. Click **Send** and wait for the run to finish.
3. Switch the source to **IQ File** and open the recording with **Open IQ…**.
4. Select the same modulation used to make the recording.
5. Click **Receive**. The message appears under **Received**, and the plots appear on the **Signal Analysis** tab.

## PlutoSDR and SX1278

### PlutoSDR

A hardware-enabled build requires SoapySDR 0.8 with development headers and the SoapyPlutoSDR driver. [Driver repository](https://github.com/pothosware/SoapyPlutoSDR)

```sh
cargo run --release --locked --features hardware
```

1. Connect the PlutoSDR, select **Hardware** on the **Transceiver** tab, and click **Find PlutoSDR**.
2. Choose the **RX** device and set **Center**, **BW**, and **RX gain**. The application uses a fixed sample rate of 500 kS/s.
3. Click **Receive**. Click **Stop** to end reception.

The application transmits through the selected **TX** device. **Authorize one RF send at the displayed settings** applies to a single send. The application uses the driver's minimum gain and limits each send to three passes and ten seconds of signal. The transmission status confirms that samples were written to the SDR stream. Check the receiver to confirm delivery.

### RP2040 with SX1278 and ST7789

To build the firmware, install Arduino CLI, the Arduino-Pico core, and the libraries listed below.

```sh
arduino-cli compile --fqbn rp2040:rp2040:generic firmware/sx1278_lab
```

For the onboard Ra-02 on a 01Space RP2040-1.14LCD board, use `PINS 18 16 19 14 7 15` if it matches the board schematic. For a separate module, specify the SPI0 and radio pin assignments with `PINS sck miso mosi nss reset dio0`. The firmware reads newline-terminated commands over USB at 115200 baud. [01Space schematic](https://raw.githubusercontent.com/01Space/RP2040-1.14LCD/main/image/RP2040-LORA%20%281%29.jpg) · [Ra-02 pinout](https://make.net.za/wp-content/datasheets/Ai%20Thinker%20Ra-02%20Datasheet%20v1%20-%20English.pdf)

- `FSK <frequency in Hz>` selects the application's frame settings. The data rate is 15,625 bit/s, the deviation is ±12.5 kHz, and the frame body is 64 bytes. The firmware configures a 64-bit preamble, sync word `D3 91 67 B2`, and NRZ encoding, with the radio's built-in CRC disabled. The protocol checks the frame and message with CRC32.
- `RX` starts reception, and `STOP` puts the radio in standby. Received frames can appear as hexadecimal text in the USB console. In FSK mode, the firmware skips the log entry if the entire line will not fit in the USB buffer.
- **Export SX1278 commands…** saves the FSK frames as `TX <hex>` commands. To issue a `TX` command, stop reception and enter `ARM` first. The authorization is valid for one command and expires after ten seconds.
- The firmware reassembles an incoming image of up to 10 KiB and checks its CRC. It then decodes a non-interlaced PNG or baseline JPEG into the RGB565 framebuffer. The image must fit within 240 × 135 pixels. The firmware displays it at its original size after a successful decode.
- `LORA <frequency in Hz>` switches the SX1278 to its own LoRa mode with SF7, 125 kHz bandwidth, a 4/5 code rate, and sync word `0x12`. This mode is intended for future comparisons with LoRa captures.

## Stack and source code

| Area | Libraries and responsibilities | Source |
| --- | --- | --- |
| Application | Rust 2024 edition. `eframe` 0.33 with Glow renders the interface, `egui_plot` 0.34 draws the plots, and `rfd` 0.15 opens native file dialogs. | [src/main.rs](src/main.rs) |
| Modem and IQ processing | `num-complex` 0.4 provides `Complex32` samples, and `rustfft` 6.4 computes FFTs. The project implements modulation, preamble detection, and symbol recovery. | [src/modem.rs](src/modem.rs), [src/work.rs](src/work.rs) |
| Channel model and recording | `rand` 0.9 and `rand_distr` 0.5 generate reproducible random phase and Gaussian noise. This module also reads and writes IQ files. | [src/signal.rs](src/signal.rs) |
| Frames and images | `crc32fast` 1.5 calculates CRC32, and `image` 0.25 decodes PNG and JPEG for previews. | [src/packet.rs](src/packet.rs), [src/work.rs](src/work.rs) |
| PlutoSDR streaming | `soapysdr` 0.5 uses SoapySDR and SoapyPlutoSDR to discover and configure the radio and stream CF32 samples. This support is enabled with `--features hardware`. | [src/hardware.rs](src/hardware.rs) |
| RP2040 firmware | Arduino C++, Arduino-Pico 6.5.0, and RadioLib 8.0.0 control the SX1278 over SPI. Adafruit ST7735 and ST7789 Library drives the display. PNGdec and JPEGDEC decode images. | [firmware/sx1278_lab/](firmware/sx1278_lab/) |

## Next steps

1. **Test the hardware link.** Verify frame exchange in both directions between PlutoSDR and SX1278, measure reception rates at different bandwidth settings, and check PNG and JPEG display on the ST7789.
2. **Expand the simulation measurements.** Plot PER against SNR with more trials, measure the operating ranges for CFO and SRO separately, add a multipath model, and record stream gap positions in IQ files.
3. **Implement LoRa PHY for one SX1278 configuration.** Add a header, whitening, forward error correction, interleaving, and Gray mapping. Verify decoding of SX1278 recordings, then test two-way communication.
4. **Compare additional modulation schemes.** Measure how Gaussian filtering ahead of the phase accumulator changes the 2-FSK spectrum in GFSK. After verifying the main link, add BPSK and QPSK experiments to study carrier phase recovery.
