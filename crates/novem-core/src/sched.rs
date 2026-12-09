// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

pub type Cycles = u64;

#[derive(Debug)]
struct Entry<E> {
    at: Cycles,
    seq: u64,
    event: E,
}

impl<E> PartialEq for Entry<E> {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}

impl<E> Eq for Entry<E> {}

impl<E> PartialOrd for Entry<E> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<E> Ord for Entry<E> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.at, self.seq).cmp(&(other.at, other.seq))
    }
}

/// Event queue on a single cycle timeline. Events due at the same cycle
/// fire in the order they were scheduled.
#[derive(Debug)]
pub struct Scheduler<E> {
    now: Cycles,
    seq: u64,
    queue: BinaryHeap<Reverse<Entry<E>>>,
}

impl<E> Default for Scheduler<E> {
    fn default() -> Self {
        Self {
            now: 0,
            seq: 0,
            queue: BinaryHeap::new(),
        }
    }
}

impl<E> Scheduler<E> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn now(&self) -> Cycles {
        self.now
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn schedule_at(&mut self, at: Cycles, event: E) {
        let seq = self.seq;
        self.seq += 1;
        self.queue.push(Reverse(Entry { at, seq, event }));
    }

    pub fn schedule_in(&mut self, delay: Cycles, event: E) {
        self.schedule_at(self.now.saturating_add(delay), event);
    }

    pub fn next_deadline(&self) -> Option<Cycles> {
        self.queue.peek().map(|Reverse(entry)| entry.at)
    }

    /// Moves time forward. Time never goes backwards.
    pub fn advance_to(&mut self, at: Cycles) {
        self.now = self.now.max(at);
    }

    pub fn advance_by(&mut self, delta: Cycles) {
        self.now = self.now.saturating_add(delta);
    }

    pub fn pop_due(&mut self) -> Option<(Cycles, E)> {
        if self.next_deadline()? > self.now {
            return None;
        }
        self.queue
            .pop()
            .map(|Reverse(entry)| (entry.at, entry.event))
    }

    /// Pending events in firing order, for a saved state.
    pub fn pending(&self) -> Vec<(Cycles, &E)> {
        let mut entries: Vec<&Entry<E>> = self.queue.iter().map(|Reverse(entry)| entry).collect();
        entries.sort_unstable_by_key(|entry| (entry.at, entry.seq));
        entries
            .into_iter()
            .map(|entry| (entry.at, &entry.event))
            .collect()
    }

    /// A scheduler at `now` with `events` pending, in the order
    /// [`Scheduler::pending`] lists them.
    pub fn restored(now: Cycles, events: impl IntoIterator<Item = (Cycles, E)>) -> Self {
        let mut scheduler = Self {
            now,
            ..Self::default()
        };
        for (at, event) in events {
            scheduler.schedule_at(at, event);
        }
        scheduler
    }

    pub fn cancel_where(&mut self, mut predicate: impl FnMut(&E) -> bool) -> usize {
        let before = self.queue.len();
        self.queue.retain(|Reverse(entry)| !predicate(&entry.event));
        before - self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_in_time_then_insertion_order() {
        let mut s = Scheduler::new();
        s.schedule_at(10, "b");
        s.schedule_at(5, "a");
        s.schedule_at(10, "c");
        assert_eq!(s.pop_due(), None);
        s.advance_to(10);
        assert_eq!(s.pop_due(), Some((5, "a")));
        assert_eq!(s.pop_due(), Some((10, "b")));
        assert_eq!(s.pop_due(), Some((10, "c")));
        assert_eq!(s.pop_due(), None);
    }

    #[test]
    fn schedule_in_is_relative_and_time_is_monotonic() {
        let mut s = Scheduler::new();
        s.advance_to(100);
        s.advance_to(50);
        assert_eq!(s.now(), 100);
        s.schedule_in(20, 1);
        assert_eq!(s.next_deadline(), Some(120));
    }

    #[test]
    fn cancel_removes_matching_events() {
        let mut s = Scheduler::new();
        for i in 0..6 {
            s.schedule_at(i, i);
        }
        assert_eq!(s.cancel_where(|e| e % 2 == 0), 3);
        s.advance_by(10);
        let fired: Vec<_> = std::iter::from_fn(|| s.pop_due()).map(|(_, e)| e).collect();
        assert_eq!(fired, [1, 3, 5]);
    }
}
