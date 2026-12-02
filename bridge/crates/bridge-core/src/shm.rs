use bridge_shm::{BridgeConsumer, BridgeMessage, MemError};
/// Read side of the driver status ring with cumulative counters for the
/// diagnostics tab. Opened once at bridge startup; drain() is polled.
pub struct ShmService {
    consumer: BridgeConsumer,
    pub last_write_seq: u64,
    pub dropped_total: u64,
    pub msgs_total: u64,
    dropped_seen: u64,
}
impl ShmService {
    /// Opens the driver region of `size` bytes. Fails when SteamVR never
    /// started the driver (no mapping yet) or the layout version mismatches.
    pub fn open(size: usize) -> Result<Self, MemError> {
        let consumer = BridgeConsumer::open(size)?;
        Ok(Self {
            consumer,
            last_write_seq: 0,
            dropped_total: 0,
            msgs_total: 0,
            dropped_seen: 0,
        })
    }
    /// Messages the consumer skipped by falling behind. Feeds the dropped
    /// counter in diagnostics.
    pub fn dropped(&self) -> u64 {
        self.consumer.dropped()
    }
    /// Messages waiting unread. Polled to size each drain batch.
    pub fn pending(&self) -> u64 {
        self.consumer.pending()
    }
    /// Pulls every queued message and refreshes the cumulative totals.
    /// Called on each UI tick; returns the batch for the caller to apply.
    pub fn drain(&mut self) -> Vec<BridgeMessage> {
        let mut out = Vec::new();
        while let Some(msg) = self.consumer.try_consume() {
            self.msgs_total += 1;
            out.push(msg);
        }
        self.last_write_seq = self.consumer.write_seq();
        let cur = self.consumer.dropped();
        self.dropped_total += cur.saturating_sub(self.dropped_seen);
        self.dropped_seen = cur;
        out
    }
}
