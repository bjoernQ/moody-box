//! I2S audio capture and playback for the ESP32-S3-BOX codec chain.
//!
//! Recording flow: ES7210 ADC → I2S RX → in-memory WAV buffer → [`crate::app::RECORDED_DATA`].
//! Playback flow: embedded PCM clips → I2S TX → ES8311 DAC → speaker.
//!
//! Pin assignments match the ESP32-S3-BOX-3; other boards may need different GPIO mappings.

use crate::app::{
    SoundFx, State, PROCESSING, RECORDED_DATA, REMAINING_RECORDING_TIME_CHANNEL, SOUND_FX_CHANNEL,
    STATE,
};
use crate::println;
use embassy_executor::Spawner;
use esp_hal::gpio::{Input, Output};
use esp_hal::i2c::master::I2c;
use esp_hal::i2s::master::{I2s, I2sRx, I2sTx};
use esp_hal::time::Rate;

const SAMPLE_RATE_HZ: u32 = 16_000;
const RECORD_BUFFER_CAPACITY: usize = 500 * 1024;
const DMA_CHUNK_SIZE: usize = 4092 * 4;

const NEUTRAL: &[u8] = include_bytes!("../assets/neutral.raw");
const HAPPY: &[u8] = include_bytes!("../assets/happy.raw");
const SAD: &[u8] = include_bytes!("../assets/sad.raw");
const ANGRY: &[u8] = include_bytes!("../assets/angry.raw");

/// Spawns the I2S capture and playback task.
pub fn spawn(spawner: &Spawner) {
    spawner.spawn(handle_i2s().unwrap());
}

#[embassy_executor::task]
async fn handle_i2s() {
    let mut pa_ctrl = Output::new(
        unsafe { esp_hal::peripherals::GPIO46::steal() },
        esp_hal::gpio::Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );
    pa_ctrl.set_high();

    let mut i2c = I2c::new(
        unsafe { esp_hal::peripherals::I2C0::steal() },
        esp_hal::i2c::master::Config::default(),
    )
    .unwrap()
    .with_sda(unsafe { esp_hal::peripherals::GPIO8::steal() })
    .with_scl(unsafe { esp_hal::peripherals::GPIO18::steal() });

    init_es7210(&mut i2c);
    init_es8311(&mut i2c);

    let dma_channel = unsafe { esp_hal::peripherals::DMA_CH1::steal() };

    let (rx_buffer, rx_descriptors, _, _) = esp_hal::dma_buffers!(DMA_CHUNK_SIZE, 0);
    let (tx_buffer, tx_descriptors, _, _) = esp_hal::dma_buffers!(DMA_CHUNK_SIZE, 0);

    let i2s = I2s::new(
        unsafe { esp_hal::peripherals::I2S0::steal() },
        dma_channel,
        esp_hal::i2s::master::Config::new_tdm_philips()
            .with_signal_loopback(true)
            .with_sample_rate(Rate::from_hz(SAMPLE_RATE_HZ))
            .with_data_format(esp_hal::i2s::master::DataFormat::Data16Channel16)
            .with_channels(esp_hal::i2s::master::Channels::STEREO),
    )
    .unwrap()
    .into_async()
    .with_mclk(unsafe { esp_hal::peripherals::GPIO2::steal() });

    let i2s_tx = i2s
        .i2s_tx
        .with_bclk(unsafe { esp_hal::peripherals::GPIO17::steal() })
        .with_ws(unsafe { esp_hal::peripherals::GPIO45::steal() })
        .with_dout(unsafe { esp_hal::peripherals::GPIO15::steal() })
        .build(tx_descriptors);

    let i2s_rx = i2s
        .i2s_rx
        .with_din(unsafe { esp_hal::peripherals::GPIO16::steal() })
        .build(rx_descriptors);

    embassy_futures::join::join(
        handle_i2s_rx(rx_buffer, i2s_rx),
        handle_i2s_tx(tx_buffer, i2s_tx),
    )
    .await;
}

fn init_es7210(i2c: &mut I2c<'_, esp_hal::Blocking>) {
    let es7210 = es7210::Es7210::new(0x40);
    let codec_cfg = es7210::CodecConfig {
        sample_rate_hz: SAMPLE_RATE_HZ,
        mclk_ratio: 256,
        i2s_format: es7210::I2sFormat::I2S,
        bit_width: es7210::I2sBits::Bits16,
        mic_bias: es7210::MicBias::V2_87,
        mic_gain: es7210::MicGain::Gain30dB,
        tdm_enable: false,
    };
    es7210.config_codec(i2c, &codec_cfg).unwrap();
    es7210.gain_set(i2c, 20).unwrap();
    es7210.set_mute(i2c, false).unwrap();
}

fn init_es8311(i2c: &mut I2c<'_, esp_hal::Blocking>) {
    let es8311 = es8311::Es8311::new(0x18);
    let clock_cfg = es8311::ClockConfig {
        mclk_inverted: false,
        sclk_inverted: false,
        mclk_from_mclk_pin: true,
        mclk_frequency: 4_096_000,
        sample_frequency: SAMPLE_RATE_HZ,
    };
    let mut delay = esp_hal::delay::Delay::new();
    es8311
        .init(
            i2c,
            &clock_cfg,
            es8311::Resolution::Bits16,
            es8311::Resolution::Bits16,
            &mut delay,
        )
        .unwrap();
    es8311.volume_set(i2c, 80, None).unwrap();
    es8311.mute(i2c, false).unwrap();
}

async fn handle_i2s_rx(rx_buffer: &'static mut [u8], i2s_rx: I2sRx<'static, esp_hal::Async>) {
    let button = Input::new(
        unsafe { esp_hal::peripherals::GPIO0::steal() },
        esp_hal::gpio::InputConfig::default().with_pull(esp_hal::gpio::Pull::Up),
    );

    let mut write_out_buffer = alloc::vec::Vec::<u8>::with_capacity(RECORD_BUFFER_CAPACITY);

    let mut recording = false;
    let mut prev_recording = false;
    let mut data = [0u8; 4092 * 3];
    let mut transaction = i2s_rx.read_dma_circular_async(rx_buffer).unwrap();
    let mut button_off_timeout = esp_hal::time::Instant::EPOCH;

    loop {
        let count = transaction.pop(&mut data).await.unwrap();

        if PROCESSING.load(core::sync::atomic::Ordering::SeqCst) {
            continue;
        }

        if recording {
            STATE.store(
                State::Recording as u32,
                core::sync::atomic::Ordering::SeqCst,
            );
        }

        let button_pressed = button.is_low();
        if button_pressed {
            button_off_timeout =
                esp_hal::time::Instant::now() + esp_hal::time::Duration::from_millis(500);
        }

        // Debounce release: keep recording briefly after the button is released.
        let button_active =
            button_pressed || (recording && esp_hal::time::Instant::now() < button_off_timeout);

        if button_active {
            recording = true;

            if !prev_recording {
                println!("recording started");
                write_out_buffer.clear();
                write_wav_header(&mut write_out_buffer);
            }

            if write_out_buffer.len() + count < write_out_buffer.capacity() {
                write_out_buffer.extend_from_slice(&data[..count]);
            } else {
                println!("recording buffer full");
            }

            let used = write_out_buffer.len().saturating_sub(WAV_HEADER_LEN);
            let capacity = write_out_buffer.capacity().saturating_sub(WAV_HEADER_LEN);
            let remaining_percent = 100 - (used * 100 / capacity.max(1));
            REMAINING_RECORDING_TIME_CHANNEL.signal(remaining_percent as u32);
        } else if prev_recording {
            recording = false;
            REMAINING_RECORDING_TIME_CHANNEL.signal(0);
            println!("recording stopped");

            finalize_wav_header(&mut write_out_buffer);

            if PROCESSING
                .compare_exchange(
                    false,
                    true,
                    core::sync::atomic::Ordering::SeqCst,
                    core::sync::atomic::Ordering::SeqCst,
                )
                .is_ok()
            {
                let slice = unsafe {
                    core::slice::from_raw_parts(write_out_buffer.as_ptr(), write_out_buffer.len())
                };
                RECORDED_DATA.signal(slice);
            }
        }

        prev_recording = recording;
    }
}

const WAV_HEADER_LEN: usize = 44;

/// Writes a placeholder PCM WAV header for 16 kHz stereo 16-bit audio.
fn write_wav_header(buffer: &mut alloc::vec::Vec<u8>) {
    buffer.extend_from_slice(b"RIFF");
    buffer.extend_from_slice(&[0u8; 4]); // file chunk size (patched on finalize)
    buffer.extend_from_slice(b"WAVE");
    buffer.extend_from_slice(b"fmt ");
    buffer.extend_from_slice(&16u32.to_le_bytes());
    buffer.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buffer.extend_from_slice(&2u16.to_le_bytes()); // stereo
    buffer.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
    buffer.extend_from_slice(&(SAMPLE_RATE_HZ * 2 * 2).to_le_bytes()); // byte rate
    buffer.extend_from_slice(&4u16.to_le_bytes()); // block align
    buffer.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buffer.extend_from_slice(b"data");
    buffer.extend_from_slice(&[0u8; 4]); // data chunk size (patched on finalize)
    debug_assert_eq!(buffer.len(), WAV_HEADER_LEN);
}

fn finalize_wav_header(buffer: &mut [u8]) {
    let sample_count = (buffer.len() - WAV_HEADER_LEN) / 2;
    let data_chunk_size = (sample_count * 2 * 16 / 8) as u32;
    let file_chunk_size = 36 + data_chunk_size;
    buffer[4..8].copy_from_slice(&file_chunk_size.to_le_bytes());
    buffer[40..44].copy_from_slice(&data_chunk_size.to_le_bytes());
}

async fn handle_i2s_tx(tx_buffer: &'static mut [u8], i2s_tx: I2sTx<'static, esp_hal::Async>) {
    let clips = &[NEUTRAL, HAPPY, SAD, ANGRY];
    let mut current_clip: Option<usize> = None;
    let mut index = 0;

    let mut transaction = i2s_tx.write_dma_circular_async(tx_buffer).unwrap();

    loop {
        if current_clip.is_none() {
            if let Some(sfx) = SOUND_FX_CHANNEL.try_take() {
                println!("playing {:?}", sfx);
                current_clip = Some(match sfx {
                    SoundFx::Neutral => 0,
                    SoundFx::Happy => 1,
                    SoundFx::Sad => 2,
                    SoundFx::Angry => 3,
                });
            }
        }

        transaction
            .push_with(|out| {
                if let Some(clip_idx) = current_clip {
                    let clip = clips[clip_idx];
                    let count = if out.len() <= clip.len() - index {
                        out.len()
                    } else {
                        current_clip = None;
                        clip.len() - index
                    };

                    out[..count].copy_from_slice(&clip[index..][..count]);
                    index += count;
                    if count < out.len() {
                        out[count..].fill(0);
                        index = 0;
                    }
                } else {
                    out.fill(0);
                }

                out.len()
            })
            .await
            .unwrap();
    }
}
