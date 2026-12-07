// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Aggregate digests for chunk transfer verification.

/// Streaming BLAKE3 aggregate hasher for chunk transfer verification.
///
/// Accumulates a single aggregate digest across all chunks in a transfer
/// session. Both sender and receiver maintain a hasher; when the transfer
/// completes they compare aggregate digests to detect any corruption or
/// truncation.
///
/// ## Usage
///
/// ```text
/// Sender                          Receiver
/// ──────                          ────────
/// hasher.update(chunk_payload)    hasher.update(received_payload)
///    ...                             ...
/// send(hasher.finalize())  ──▶  compare aggregates
/// ```
pub struct ChunkAggregateHasher {
    inner: blake3::Hasher,
    chunks_hashed: u64,
    total_bytes_hashed: u64,
}

impl Default for ChunkAggregateHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkAggregateHasher {
    /// Create a new aggregate hasher, keyed with a domain-separation context.
    #[must_use]
    pub fn new() -> Self {
        let mut inner = blake3::Hasher::new();
        // Domain-separate the aggregate hasher from per-chunk digests.
        inner.update(b"tidefs-chunk-shipper-aggregate-v1");
        Self {
            inner,
            chunks_hashed: 0,
            total_bytes_hashed: 0,
        }
    }

    /// Feed a chunk payload into the aggregate.
    pub fn update(&mut self, payload: &[u8]) {
        // Include chunk length prefix for domain separation between chunks.
        let len_prefix = (payload.len() as u64).to_le_bytes();
        self.inner.update(&len_prefix);
        self.inner.update(payload);
        self.chunks_hashed += 1;
        self.total_bytes_hashed += payload.len() as u64;
    }

    /// Finalize and return the aggregate BLAKE3 digest.
    #[must_use]
    pub fn finalize(&self) -> [u8; 32] {
        let mut hasher = self.inner.clone();
        // Finalize with chunk count for additional domain separation.
        hasher.update(&self.chunks_hashed.to_le_bytes());
        *hasher.finalize().as_bytes()
    }

    /// Number of chunks fed into this hasher.
    #[must_use]
    pub fn chunks_hashed(&self) -> u64 {
        self.chunks_hashed
    }

    /// Total bytes fed into this hasher.
    #[must_use]
    pub fn total_bytes_hashed(&self) -> u64 {
        self.total_bytes_hashed
    }

    /// Reset the hasher for a new transfer.
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_hasher_empty_finalize_is_deterministic() {
        let h1 = ChunkAggregateHasher::new();
        let h2 = ChunkAggregateHasher::new();
        assert_eq!(h1.finalize(), h2.finalize());
    }

    #[test]
    fn aggregate_hasher_same_chunks_produce_same_digest() {
        let mut h1 = ChunkAggregateHasher::new();
        let mut h2 = ChunkAggregateHasher::new();

        h1.update(b"chunk-a");
        h1.update(b"chunk-b");
        h2.update(b"chunk-a");
        h2.update(b"chunk-b");

        assert_eq!(h1.finalize(), h2.finalize());
    }

    #[test]
    fn aggregate_hasher_different_chunks_produce_different_digest() {
        let mut h1 = ChunkAggregateHasher::new();
        let mut h2 = ChunkAggregateHasher::new();

        h1.update(b"chunk-a");
        h1.update(b"chunk-b");
        h2.update(b"chunk-a");
        h2.update(b"chunk-x"); // different

        assert_ne!(h1.finalize(), h2.finalize());
    }

    #[test]
    fn aggregate_hasher_order_matters() {
        let mut h1 = ChunkAggregateHasher::new();
        let mut h2 = ChunkAggregateHasher::new();

        h1.update(b"first");
        h1.update(b"second");
        h2.update(b"second");
        h2.update(b"first");

        assert_ne!(h1.finalize(), h2.finalize());
    }

    #[test]
    fn aggregate_hasher_counts_are_accurate() {
        let mut h = ChunkAggregateHasher::new();
        assert_eq!(h.chunks_hashed(), 0);
        assert_eq!(h.total_bytes_hashed(), 0);

        h.update(b"abc"); // 3 bytes
        assert_eq!(h.chunks_hashed(), 1);
        assert_eq!(h.total_bytes_hashed(), 3);

        h.update(b"12345"); // 5 bytes
        assert_eq!(h.chunks_hashed(), 2);
        assert_eq!(h.total_bytes_hashed(), 8);
    }

    #[test]
    fn aggregate_hasher_reset_clears_state() {
        let mut h = ChunkAggregateHasher::new();
        h.update(b"some data");
        let d1 = h.finalize();

        h.reset();
        h.update(b"different");
        let d2 = h.finalize();

        assert_ne!(d1, d2);

        // After reset, should match a fresh hasher with same data
        let mut fresh = ChunkAggregateHasher::new();
        fresh.update(b"different");
        assert_eq!(h.finalize(), fresh.finalize());
    }

    #[test]
    fn aggregate_hasher_different_lengths_differ() {
        let mut h1 = ChunkAggregateHasher::new();
        let mut h2 = ChunkAggregateHasher::new();

        h1.update(b"short");
        h2.update(b"shortlonger");

        assert_ne!(h1.finalize(), h2.finalize());
    }

    #[test]
    fn aggregate_digest_mismatch_detected_on_truncated_transfer() {
        let mut sender_hasher = ChunkAggregateHasher::new();
        let mut receiver_hasher = ChunkAggregateHasher::new();

        let all_chunks: Vec<Vec<u8>> = (0..3).map(|i| format!("chunk-{i}").into_bytes()).collect();

        // Sender hashes all 3
        for chunk in &all_chunks {
            sender_hasher.update(chunk);
        }

        // Receiver only gets 2 (simulated loss)
        for chunk in &all_chunks[..2] {
            receiver_hasher.update(chunk);
        }

        assert_ne!(sender_hasher.finalize(), receiver_hasher.finalize());
    }
}
