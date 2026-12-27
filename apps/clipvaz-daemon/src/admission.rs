//! Bounded per-connection mutation admission and replay tracker.
//! Keeps pending entries separate from the fixed terminal cache and stores no payloads.

use clipvaz_protocol::{MAX_PENDING_OPERATIONS, MAX_TERMINAL_RECORDS, WireErrorCode};

/// Payload-free record of a terminal mutation outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalOutcome {
    Succeeded { revision: u64, operation_id: u64 },
    Rejected { code: WireErrorCode },
}

/// Decision returned when admitting a mutation sequence on a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    Admitted { operation_id: u64 },
    DuplicatePending { operation_id: u64 },
    DuplicateTerminal { outcome: TerminalOutcome },
    Conflict,
    Busy,
}

#[derive(Debug, Clone, Copy)]
struct PendingEntry {
    sequence: u64,
    op_tag: u16,
    fingerprint: u64,
    operation_id: u64,
}

#[derive(Debug, Clone, Copy)]
struct TerminalEntry {
    sequence: u64,
    op_tag: u16,
    fingerprint: u64,
    outcome: TerminalOutcome,
}

/// Fixed-capacity admission tracker for one ordered IPC connection.
pub struct ReplayTracker {
    high_water: u64,
    next_op_id: u64,
    pending: [Option<PendingEntry>; MAX_PENDING_OPERATIONS],
    terminal: [Option<TerminalEntry>; MAX_TERMINAL_RECORDS],
    terminal_cursor: usize,
}

impl Default for ReplayTracker {
    fn default() -> Self {
        Self::new(1)
    }
}

impl ReplayTracker {
    pub fn new(first_op_id: u64) -> Self {
        Self {
            high_water: 0,
            next_op_id: first_op_id,
            pending: [None; MAX_PENDING_OPERATIONS],
            terminal: [None; MAX_TERMINAL_RECORDS],
            terminal_cursor: 0,
        }
    }

    /// Admits or deduplicates `(sequence, op_tag, fingerprint)`.
    /// Never evicts pending work; a `Busy` rejection consumes the sequence.
    pub fn admit(&mut self, sequence: u64, op_tag: u16, fingerprint: u64) -> AdmissionDecision {
        if sequence == 0 {
            return AdmissionDecision::Conflict;
        }

        if let Some(entry) = self
            .pending
            .iter()
            .flatten()
            .find(|e| e.sequence == sequence)
        {
            return if entry.op_tag == op_tag && entry.fingerprint == fingerprint {
                AdmissionDecision::DuplicatePending {
                    operation_id: entry.operation_id,
                }
            } else {
                AdmissionDecision::Conflict
            };
        }

        if let Some(entry) = self
            .terminal
            .iter()
            .flatten()
            .find(|e| e.sequence == sequence)
        {
            return if entry.op_tag == op_tag && entry.fingerprint == fingerprint {
                AdmissionDecision::DuplicateTerminal {
                    outcome: entry.outcome,
                }
            } else {
                AdmissionDecision::Conflict
            };
        }

        // Expired (evicted) sequence <= high_water or sequence gap (> high_water + 1).
        let Some(expected) = self.high_water.checked_add(1) else {
            return AdmissionDecision::Conflict;
        };
        if sequence != expected {
            return AdmissionDecision::Conflict;
        }

        let Some(slot) = self.pending.iter_mut().find(|slot| slot.is_none()) else {
            // Busy after sequence admission consumes the sequence and records the rejection.
            self.high_water = sequence;
            self.record_terminal(
                sequence,
                op_tag,
                fingerprint,
                TerminalOutcome::Rejected {
                    code: WireErrorCode::Busy,
                },
            );
            return AdmissionDecision::Busy;
        };

        let operation_id = self.next_op_id;
        let Some(next_id) = self.next_op_id.checked_add(1) else {
            return AdmissionDecision::Conflict;
        };
        self.next_op_id = next_id;
        self.high_water = sequence;
        *slot = Some(PendingEntry {
            sequence,
            op_tag,
            fingerprint,
            operation_id,
        });
        AdmissionDecision::Admitted { operation_id }
    }

    /// Moves a pending operation into the bounded terminal cache.
    pub fn finish(&mut self, sequence: u64, outcome: TerminalOutcome) -> bool {
        let Some(slot) = self
            .pending
            .iter_mut()
            .find(|slot| matches!(slot, Some(entry) if entry.sequence == sequence))
        else {
            return false;
        };
        let Some(entry) = slot.take() else {
            return false;
        };
        self.record_terminal(sequence, entry.op_tag, entry.fingerprint, outcome);
        true
    }

    fn record_terminal(
        &mut self,
        sequence: u64,
        op_tag: u16,
        fingerprint: u64,
        outcome: TerminalOutcome,
    ) {
        self.terminal[self.terminal_cursor] = Some(TerminalEntry {
            sequence,
            op_tag,
            fingerprint,
            outcome,
        });
        self.terminal_cursor = (self.terminal_cursor + 1) % MAX_TERMINAL_RECORDS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_pending_terminal_and_conflicts_on_changed_args() {
        let mut tracker = ReplayTracker::new(10);
        assert_eq!(
            tracker.admit(1, 1, 0xAA),
            AdmissionDecision::Admitted { operation_id: 10 }
        );
        assert_eq!(
            tracker.admit(1, 1, 0xAA),
            AdmissionDecision::DuplicatePending { operation_id: 10 }
        );
        assert_eq!(tracker.admit(1, 1, 0xBB), AdmissionDecision::Conflict);

        let outcome = TerminalOutcome::Succeeded {
            revision: 3,
            operation_id: 10,
        };
        assert!(tracker.finish(1, outcome));
        assert_eq!(
            tracker.admit(1, 1, 0xAA),
            AdmissionDecision::DuplicateTerminal { outcome }
        );
        assert_eq!(tracker.admit(1, 2, 0xAA), AdmissionDecision::Conflict);
    }

    #[test]
    fn rejects_gaps_and_never_evicts_pending_on_busy() {
        let mut tracker = ReplayTracker::default();
        assert_eq!(tracker.admit(0, 1, 1), AdmissionDecision::Conflict);
        assert_eq!(tracker.admit(2, 1, 1), AdmissionDecision::Conflict);

        for seq in 1..=MAX_PENDING_OPERATIONS as u64 {
            assert!(matches!(
                tracker.admit(seq, 1, seq),
                AdmissionDecision::Admitted { .. }
            ));
        }

        let busy_seq = MAX_PENDING_OPERATIONS as u64 + 1;
        assert_eq!(tracker.admit(busy_seq, 1, 99), AdmissionDecision::Busy);
        assert_eq!(
            tracker.admit(busy_seq, 1, 99),
            AdmissionDecision::DuplicateTerminal {
                outcome: TerminalOutcome::Rejected {
                    code: WireErrorCode::Busy
                }
            }
        );
        // Existing pending slot 1 must remain intact.
        assert_eq!(
            tracker.admit(1, 1, 1),
            AdmissionDecision::DuplicatePending { operation_id: 1 }
        );
        // Finishing one slot allows the next sequence.
        assert!(tracker.finish(
            1,
            TerminalOutcome::Succeeded {
                revision: 1,
                operation_id: 1,
            }
        ));
        assert!(matches!(
            tracker.admit(busy_seq + 1, 1, 100),
            AdmissionDecision::Admitted { .. }
        ));
    }

    #[test]
    fn evicted_terminal_sequence_returns_conflict() {
        let mut tracker = ReplayTracker::default();
        let total = MAX_TERMINAL_RECORDS as u64 + 5;
        for seq in 1..=total {
            assert!(matches!(
                tracker.admit(seq, 1, seq),
                AdmissionDecision::Admitted { .. }
            ));
            assert!(tracker.finish(
                seq,
                TerminalOutcome::Succeeded {
                    revision: seq,
                    operation_id: seq,
                }
            ));
        }
        assert_eq!(tracker.admit(1, 1, 1), AdmissionDecision::Conflict);
        assert_eq!(
            tracker.admit(total, 1, total),
            AdmissionDecision::DuplicateTerminal {
                outcome: TerminalOutcome::Succeeded {
                    revision: total,
                    operation_id: total,
                }
            }
        );
    }
}
