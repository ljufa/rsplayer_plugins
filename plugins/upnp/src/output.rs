//! One audio stream to RSPlayer, written by its own thread: a write waits
//! while RSPlayer's output is full, for good when the audio device is
//! stuck, and the engine must still take commands then.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rsplayer_plugin_sdk::{Clock, Host, SampleFormat};

/// RSPlayer drops what it has buffered when a stream closes. This much
/// silence after the last track pushes its end out.
const TAIL_MS: u32 = 400;
/// Longest wait for the end of the last track.
const FINISH_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Status {
    /// Audio is flowing.
    started: AtomicBool,
    cancelled: AtomicBool,
    /// Why RSPlayer refused the stream.
    refused: Mutex<Option<String>>,
}

pub struct Output {
    pub rate: u32,
    pub channels: u16,
    blocks: SyncSender<Vec<f32>>,
    done: Receiver<()>,
    status: Arc<Status>,
}

pub enum Sent {
    Yes,
    /// The output is full: try the block again in a moment.
    Full(Vec<f32>),
    /// RSPlayer closed the stream, or refused it with a reason.
    Closed(Option<String>),
}

impl Output {
    pub fn open(host: &Host, rate: u32, channels: u16) -> std::io::Result<Self> {
        let (blocks, queue) = mpsc::sync_channel(1);
        let (done_tx, done) = mpsc::sync_channel(1);
        let status = Arc::new(Status::default());
        let (host, thread_status) = (host.clone(), status.clone());
        std::thread::Builder::new().name("output".into()).spawn(move || {
            write(&host, rate, channels, &queue, &thread_status);
            let _ = done_tx.send(());
        })?;
        Ok(Self {
            rate,
            channels,
            blocks,
            done,
            status,
        })
    }

    pub fn send(&self, samples: Vec<f32>) -> Sent {
        match self.blocks.try_send(samples) {
            Ok(()) => Sent::Yes,
            Err(TrySendError::Full(samples)) => Sent::Full(samples),
            Err(TrySendError::Disconnected(_)) => {
                Sent::Closed(self.status.refused.lock().unwrap_or_else(PoisonError::into_inner).take())
            }
        }
    }

    pub fn started(&self) -> bool {
        self.status.started.load(Ordering::Acquire)
    }

    /// Plays out what was sent, then closes the stream.
    pub fn finish(self) {
        let Self { blocks, done, .. } = self;
        drop(blocks);
        let _ = done.recv_timeout(FINISH_TIMEOUT);
    }

    /// Closes the stream now. (A thread stuck in a write ends when RSPlayer
    /// lets go of the stream, at the latest when the next one opens.)
    pub fn cancel(self) {
        self.status.cancelled.store(true, Ordering::Release);
    }
}

fn write(host: &Host, rate: u32, channels: u16, queue: &Receiver<Vec<f32>>, status: &Status) {
    let mut writer = match host.open_audio(rate, channels, SampleFormat::F32le, Clock::Paced) {
        Ok(writer) => writer,
        Err(e) => {
            *status.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.to_string());
            return;
        }
    };
    while let Ok(samples) = queue.recv() {
        if status.cancelled.load(Ordering::Acquire) {
            return;
        }
        if let Err(e) = writer.write_f32(&samples) {
            log::debug!("audio stream closed: {e}");
            return;
        }
        status.started.store(true, Ordering::Release);
    }
    if !status.cancelled.load(Ordering::Acquire) {
        let frames = rate * TAIL_MS / 1000;
        let _ = writer.write_f32(&vec![0.0; frames as usize * usize::from(channels)]);
    }
}
