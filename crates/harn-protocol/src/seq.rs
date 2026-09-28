/// Assigns event sequence numbers that start at 1.
///
/// Zero means no event has been issued.
#[derive(Debug)]
pub struct SeqCounter {
    next: u64,
}

impl SeqCounter {
    /// Create a counter whose first issued value is 1.
    pub fn new() -> Self {
        Self { next: 1 }
    }

    /// Return the next sequence number without consuming it.
    pub fn peek(&self) -> u64 {
        self.next
    }

    /// Consume and return the next sequence number.
    pub fn issue(&mut self) -> u64 {
        let seq = self.next;
        self.next = self.next.saturating_add(1);
        seq
    }

    /// Return the last consumed value, or 0 when none was consumed.
    pub fn last_issued(&self) -> u64 {
        self.next.saturating_sub(1)
    }
}

impl Default for SeqCounter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::SeqCounter;

    #[test]
    fn starts_at_one_and_reports_last() {
        let mut counter = SeqCounter::new();
        assert_eq!(counter.last_issued(), 0);
        assert_eq!(counter.peek(), 1);
        assert_eq!(counter.issue(), 1);
        assert_eq!(counter.peek(), 2);
        assert_eq!(counter.issue(), 2);
        assert_eq!(counter.last_issued(), 2);
    }
}
