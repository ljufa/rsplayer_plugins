//! What the renderer is doing, shared by the engine (which changes it), the
//! SOAP actions (which read it) and the event sender.

use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::didl::TrackInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    #[default]
    NoMedia,
    Stopped,
    /// Opening or buffering a track that will play.
    Transitioning,
    Playing,
    Paused,
}

impl Transport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoMedia => "NO_MEDIA_PRESENT",
            Self::Stopped => "STOPPED",
            Self::Transitioning => "TRANSITIONING",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED_PLAYBACK",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Transitioning | Self::Playing)
    }
}

/// A URI and its DIDL-Lite metadata, as the control app sent them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Media {
    pub uri: String,
    pub metadata: String,
}

#[derive(Debug, Clone, Default)]
pub struct State {
    pub transport: Transport,
    /// The last playback attempt failed.
    pub failed: bool,
    pub media: Media,
    pub next: Option<Media>,
    pub track: TrackInfo,
    pub duration_ms: Option<u64>,
    pub position_ms: u64,
    pub volume: u8,
    pub mute: bool,
}

pub struct Shared {
    state: Mutex<State>,
    changed: Sender<()>,
}

impl Shared {
    pub fn new(changed: Sender<()>) -> Self {
        Self {
            state: Mutex::new(State {
                volume: 50,
                ..State::default()
            }),
            changed,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn snapshot(&self) -> State {
        self.lock().clone()
    }

    /// Changes the state and wakes the event sender. The position is not
    /// evented (UPnP control apps poll it): set it through [`Self::lock`].
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.lock());
        let _ = self.changed.send(());
    }
}
