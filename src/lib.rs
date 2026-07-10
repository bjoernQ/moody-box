//! Cutebot — voice-reactive robot eyes demo for the ESP32-S3-BOX.
//!
//! Reusable building blocks:
//! - [`app`] — shared state and inter-task channels
//! - [`audio`] — I2S recording/playback with ES7210/ES8311 codecs
//! - [`gemini`] — TLS Gemini REST client with base64 WAV upload
//! - [`roboeyes`] — animated robot eyes renderer ([FluxGarage RoboEyes](https://github.com/FluxGarage/RoboEyes) port, GPL-3.0)
//! - [`spi_dma_displayinterface`] — DMA SPI display interface for mipidsi
//! - [`ui`] — display loop and visual effects

#![no_std]

extern crate alloc;

pub mod app;
pub mod audio;
pub mod gemini;
pub mod net;
pub mod println;
pub mod roboeyes;
pub mod spi_dma_displayinterface;
pub mod ui;
