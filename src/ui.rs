//! Display loop running on the second CPU core.
//!
//! Initializes the ILI9341 panel over SPI+DMA and renders either a scrolling
//! log console or animated [`crate::roboeyes::RoboEyes`] depending on [`crate::app::Mode`].

use core::cell::RefCell;

use crate::app::{
    Emotion, Mode, State, EMOTION_CHANNEL, MODE, REMAINING_RECORDING_TIME_CHANNEL, STATE,
};
use crate::roboeyes::{Mood, RoboEyes};
use crate::spi_dma_displayinterface;
use alloc::string::String;
use alloc::vec::Vec;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::blocking_mutex::Mutex;
use embedded_graphics::draw_target::DrawTarget;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, RgbColor};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::text::Text;
use embedded_graphics::Drawable;
use esp_backtrace as _;
use esp_hal::delay::Delay;
use esp_hal::gpio::{DriveMode, Level, Output, OutputConfig};
use esp_hal::spi::master::Spi;
use esp_hal::time::{Duration, Instant, Rate};
use mipidsi::Builder;

const DISPLAY_WIDTH: usize = 320;
const DISPLAY_HEIGHT: usize = 240;

pub static LOG_BUFFER: Mutex<CriticalSectionRawMutex, RefCell<Vec<String>>> =
    Mutex::new(RefCell::new(Vec::new()));

/// Runs the display loop. Intended to be started on the second CPU core.
pub fn run_ui() {
    let sclk = unsafe { esp_hal::peripherals::GPIO7::steal() };
    let mosi = unsafe { esp_hal::peripherals::GPIO6::steal() };
    let cs = unsafe { esp_hal::peripherals::GPIO5::steal() };
    let dc = Output::new(
        unsafe { esp_hal::peripherals::GPIO4::steal() },
        Level::Low,
        OutputConfig::default(),
    );
    let mut gpio_backlight = Output::new(
        unsafe { esp_hal::peripherals::GPIO47::steal() },
        Level::Low,
        OutputConfig::default(),
    );
    let rst = Output::new(
        unsafe { esp_hal::peripherals::GPIO48::steal() },
        Level::High,
        OutputConfig::default().with_drive_mode(DriveMode::OpenDrain),
    );

    let spi = Spi::new(
        unsafe { esp_hal::peripherals::SPI2::steal() },
        esp_hal::spi::master::Config::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(esp_hal::spi::Mode::_0),
    )
    .unwrap()
    .with_sck(sclk)
    .with_mosi(mosi)
    .with_cs(cs)
    .with_dma(unsafe { esp_hal::peripherals::DMA_CH0::steal() });

    let mut delay = Delay::new();
    gpio_backlight.set_high();

    let di = spi_dma_displayinterface::new_no_cs(DISPLAY_WIDTH * DISPLAY_HEIGHT * 2, spi, dc);

    // ESP32-S3-BOX display power-up delay: too short → fuzzy image, none → blank panel.
    delay.delay_millis(500);

    let mut display = Builder::new(mipidsi::models::ILI9341Rgb565, di)
        .display_size(240, 320)
        .orientation(
            mipidsi::options::Orientation::new()
                .flip_vertical()
                .flip_horizontal(),
        )
        .color_order(mipidsi::options::ColorOrder::Bgr)
        .reset_pin(rst)
        .init(&mut delay)
        .unwrap();

    let mut buffer = alloc::boxed::Box::new([Rgb565::new(0, 0, 0); DISPLAY_WIDTH * DISPLAY_HEIGHT]);
    let mut fbuf =
        embedded_graphics_framebuf::FrameBuf::new(buffer.as_mut(), DISPLAY_WIDTH, DISPLAY_HEIGHT);

    let text_style = MonoTextStyle::new(
        &embedded_graphics::mono_font::ascii::FONT_6X10,
        Rgb565::WHITE,
    );
    let progress_style = PrimitiveStyle::with_fill(Rgb565::new(32, 32, 0));

    let mut robo_eyes = RoboEyes::new(DISPLAY_WIDTH as i32 - 10, DISPLAY_HEIGHT as i32);
    robo_eyes.set_autoblinker(true, 2, 2);
    robo_eyes.set_idle_mode(true, 3, 2);
    robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(18, 45, 25));

    let mut last_non_neutral_change = Instant::now();
    let mut last_error_ts = Instant::now();
    let mut seen_error = false;
    let time = Instant::now();
    let mut effect_frame = 0u32;
    let mut remaining_percent = 0u32;

    loop {
        if let Some(emotion) = EMOTION_CHANNEL.try_take() {
            apply_emotion(&mut robo_eyes, emotion);
            if emotion != Emotion::Neutral {
                last_non_neutral_change = Instant::now();
            }
        }

        if robo_eyes.mood() != Mood::Default
            && Instant::now() > last_non_neutral_change + Duration::from_secs(5)
        {
            robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(18, 45, 25));
            robo_eyes.set_mood(Mood::Default);
            STATE.store(State::Normal as u32, core::sync::atomic::Ordering::SeqCst);
        }

        let state = State::from_u32(STATE.load(core::sync::atomic::Ordering::SeqCst));

        if state == State::Error && !seen_error {
            seen_error = true;
            last_error_ts = Instant::now();
        }

        if state == State::Error && Instant::now() > last_error_ts + Duration::from_secs(5) {
            STATE.store(State::Normal as u32, core::sync::atomic::Ordering::SeqCst);
            seen_error = false;
        }

        if MODE.load(core::sync::atomic::Ordering::SeqCst) == Mode::Visuals as u32 {
            fbuf.clear(Rgb565::BLACK).unwrap();

            robo_eyes.update(time.elapsed().as_millis() as u64);
            robo_eyes.draw(&mut fbuf).unwrap();

            scanline_effects(fbuf.data.as_mut(), effect_frame);
            effect_frame = effect_frame.wrapping_add(1);

            if let Some(percent) = REMAINING_RECORDING_TIME_CHANNEL.try_take() {
                remaining_percent = percent;
            }

            if remaining_percent > 0 {
                Rectangle::new(
                    Point::new(5, 230),
                    embedded_graphics::prelude::Size::new(310 * remaining_percent / 100, 5),
                )
                .into_styled(progress_style)
                .draw(&mut fbuf)
                .unwrap();
            }

            match state {
                State::Normal | State::Recording => {}
                State::WaitingForAnswer => {
                    Text::new("> Waiting...", Point::new(30, 230), text_style)
                        .draw(&mut fbuf)
                        .unwrap();
                }
                State::Error => {
                    Text::new("> Got error :(", Point::new(30, 230), text_style)
                        .draw(&mut fbuf)
                        .unwrap();
                }
            }
        } else {
            LOG_BUFFER.lock(|buf| {
                for (i, line) in buf.borrow().iter().enumerate() {
                    Text::new(line, Point::new(0, 8 * i as i32), text_style)
                        .draw(&mut fbuf)
                        .unwrap();
                }
            });
        }

        display
            .set_pixels(
                0,
                0,
                DISPLAY_WIDTH as u16,
                DISPLAY_HEIGHT as u16,
                fbuf.data.as_mut().iter().cloned(),
            )
            .unwrap();
    }
}

fn apply_emotion(robo_eyes: &mut RoboEyes, emotion: Emotion) {
    match emotion {
        Emotion::Neutral => {
            robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(18, 45, 25));
            robo_eyes.set_mood(Mood::Default);
        }
        Emotion::Happy => {
            robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(23, 59, 7));
            robo_eyes.set_mood(Mood::Happy);
        }
        Emotion::Sad => {
            robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(14, 5, 29));
            robo_eyes.set_mood(Mood::Tired);
        }
        Emotion::Angry => {
            robo_eyes.set_colors(Rgb565::BLACK, Rgb565::new(29, 18, 2));
            robo_eyes.set_mood(Mood::Angry);
        }
    }
}

/// CRT-style scanline dimming and occasional horizontal glitch bands.
fn scanline_effects(buffer: &mut [Rgb565], frame: u32) {
    let rng = esp_hal::rng::Rng::new();
    let glitch_start = (rng.random() % 450) as usize;
    let frame = frame as usize;

    for y in 0..DISPLAY_HEIGHT {
        if (y + frame / 4) % 3 == 0 {
            for px in &mut buffer[y * DISPLAY_WIDTH..][..DISPLAY_WIDTH] {
                let c = Rgb565::from(*px);
                *px = Rgb565::new(c.r() / 2, c.g() / 2, c.b() / 2);
            }
        }

        if y >= glitch_start && y <= glitch_start + 40 {
            let shift = rng.random() % 6;
            let line = &mut buffer[y * DISPLAY_WIDTH..][..DISPLAY_WIDTH];
            line.rotate_left(shift as usize);
        }
    }
}
