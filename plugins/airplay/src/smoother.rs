//! Turns bursts back into a steady stream. When a packet is lost, the
//! library holds everything after it for up to 32 packets (about 0.25 s),
//! then hands it over at once. Every block is therefore released [`DELAY`]
//! after the moment it should have arrived, by the sender's sample count.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Longer than the library's hold.
pub const DELAY: Duration = Duration::from_millis(400);
/// More than this queued (a sender far ahead) starts the timeline over.
const MAX_AHEAD: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Smoother {
    /// When the next block should arrive.
    expected: Option<Instant>,
    queue: VecDeque<(Instant, Vec<f32>)>,
}

impl Smoother {
    pub fn push(&mut self, now: Instant, samples: Vec<f32>, duration: Duration) {
        let mut expected = self.expected.unwrap_or(now);
        if now > expected + DELAY || expected > now + MAX_AHEAD {
            expected = now;
        } else if now < expected {
            // Follow the earliest arrivals quickly: they were not held up.
            expected -= (expected - now) / 100;
        } else {
            // Late is mostly a hold-up; follow slowly, for clock drift.
            expected += (now - expected) / 2000;
        }
        self.queue.push_back((expected + DELAY, samples));
        self.expected = Some(expected + duration);
    }

    pub fn pop(&mut self, now: Instant) -> Option<Vec<f32>> {
        self.queue.pop_front_if(|(due, _)| *due <= now).map(|(_, samples)| samples)
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.queue.front().map(|(due, _)| *due)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: Duration = Duration::from_millis(8);

    #[test]
    fn a_held_up_burst_comes_out_steady() {
        let start = Instant::now();
        let mut s = Smoother::default();
        // Blocks 100 to 131 arrive together, with block 131.
        let arrivals: Vec<Duration> = (0..400u32).map(|i| BLOCK * if (100..131).contains(&i) { 131 } else { i }).collect();
        let (mut next, mut out) = (0, Vec::new());
        for ms in 0..4000u64 {
            let now = start + Duration::from_millis(ms);
            while next < arrivals.len() && start + arrivals[next] <= now {
                s.push(now, vec![0.0], BLOCK);
                next += 1;
            }
            while s.pop(now).is_some() {
                out.push(ms);
            }
        }
        assert_eq!(out.len(), 400);
        assert!(out[0] >= 400);
        let gaps: Vec<u64> = out.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|g| (5..=11).contains(g)), "{gaps:?}");
    }

    #[test]
    fn a_long_outage_starts_over_and_clear_empties() {
        let start = Instant::now();
        let mut s = Smoother::default();
        s.push(start, vec![1.0], BLOCK);
        assert!(s.pop(start).is_none());
        assert!(s.pop(start + DELAY).is_some());
        let later = start + Duration::from_secs(5);
        s.push(later, vec![2.0], BLOCK);
        assert_eq!(s.next_due(), Some(later + DELAY));
        s.clear();
        assert!(s.pop(later + DELAY).is_none());
    }
}
