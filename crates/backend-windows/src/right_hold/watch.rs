//! Receipts for individual `SendInput` batches. Late callbacks belong only to
//! their original batch. Shutdown waits for all outstanding receipts within its cap.
use std::collections::VecDeque;
use std::time::Instant;

const FIRST_TAG: usize = 0x5248_4c45;

struct Receipt {
    tag: usize,
    remaining: usize,
    started: Instant,
}

#[derive(Default)]
pub(super) struct ReplayWatch {
    current: usize,
    receipts: VecDeque<Receipt>,
}

impl ReplayWatch {
    pub fn expect(&mut self, count: usize, now: Instant) -> usize {
        self.receipts.retain(|receipt| receipt.remaining > 0);
        self.current = self.current.wrapping_add(1).max(FIRST_TAG);
        self.receipts.push_back(Receipt {
            tag: self.current,
            remaining: count,
            started: now,
        });
        self.current
    }

    pub fn tag(&self) -> usize {
        self.current
    }

    pub fn seen(&mut self, tag: usize) {
        if let Some(receipt) = self.receipts.iter_mut().find(|receipt| receipt.tag == tag) {
            receipt.remaining = receipt.remaining.saturating_sub(1);
        }
    }

    pub fn refused(&mut self, count: usize) {
        if let Some(receipt) = self.receipts.back_mut() {
            receipt.remaining = receipt.remaining.saturating_sub(count);
        }
    }

    pub fn waiting(&self) -> bool {
        self.receipts.iter().any(|receipt| receipt.remaining > 0)
    }

    /// Expire each batch once, including older batches superseded by a new one.
    pub fn expire(&mut self, now: Instant) -> usize {
        let mut unseen = 0;
        self.receipts.retain(|receipt| {
            if now.saturating_duration_since(receipt.started) >= super::shutdown::REPLAY_WAIT {
                unseen += receipt.remaining;
                false
            } else {
                receipt.remaining > 0
            }
        });
        unseen
    }

    /// The hook is being removed; callbacks still outstanding cannot arrive here.
    pub fn finish(&mut self) -> usize {
        self.receipts
            .drain(..)
            .map(|receipt| receipt.remaining)
            .sum()
    }

    #[cfg(test)]
    pub fn unseen(&self) -> usize {
        self.receipts
            .back()
            .filter(|receipt| receipt.tag == self.current)
            .map_or(0, |receipt| receipt.remaining)
    }
}
