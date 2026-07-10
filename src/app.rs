//! Shared application state and inter-task communication channels.
//!
//! Tasks communicate through [`embassy_sync::signal::Signal`]s and atomics defined here.
//! This keeps the display loop, audio pipeline, and network/Gemini task decoupled.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use portable_atomic::AtomicBool;

/// Detected emotional reaction from the Gemini API.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Emotion {
    Neutral,
    Happy,
    Sad,
    Angry,
}

/// Display mode: boot-time console log view or animated robot eyes.
#[repr(u32)]
pub enum Mode {
    Console = 0,
    Visuals = 1,
}

/// High-level UI / interaction state shown on the display.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u32)]
pub enum State {
    Normal = 0,
    Recording = 1,
    WaitingForAnswer = 2,
    Error = 3,
}

impl State {
    pub fn from_u32(value: u32) -> Self {
        match value {
            x if x == Self::Normal as u32 => Self::Normal,
            x if x == Self::Recording as u32 => Self::Recording,
            x if x == Self::WaitingForAnswer as u32 => Self::WaitingForAnswer,
            x if x == Self::Error as u32 => Self::Error,
            _ => Self::Normal,
        }
    }
}

/// Sound effect to play after an emotion is detected.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SoundFx {
    Neutral,
    Happy,
    Sad,
    Angry,
}

impl From<Emotion> for SoundFx {
    fn from(emotion: Emotion) -> Self {
        match emotion {
            Emotion::Neutral => SoundFx::Neutral,
            Emotion::Happy => SoundFx::Happy,
            Emotion::Sad => SoundFx::Sad,
            Emotion::Angry => SoundFx::Angry,
        }
    }
}

/// True while a recording is being uploaded and processed by Gemini.
pub static PROCESSING: AtomicBool = AtomicBool::new(false);

pub static MODE: portable_atomic::AtomicU32 = portable_atomic::AtomicU32::new(Mode::Console as u32);

pub static STATE: portable_atomic::AtomicU32 =
    portable_atomic::AtomicU32::new(State::Normal as u32);

/// Signals a new emotion to the display task.
pub static EMOTION_CHANNEL: Signal<CriticalSectionRawMutex, Emotion> = Signal::new();

/// Remaining recording capacity as a percentage (100 = full, 0 = idle).
pub static REMAINING_RECORDING_TIME_CHANNEL: Signal<CriticalSectionRawMutex, u32> = Signal::new();

/// Signals a completed WAV recording buffer to the Gemini task.
pub static RECORDED_DATA: Signal<CriticalSectionRawMutex, &'static [u8]> = Signal::new();

/// Signals which sound clip the playback task should play.
pub static SOUND_FX_CHANNEL: Signal<CriticalSectionRawMutex, SoundFx> = Signal::new();
