count < MAX_DATA_SEGMENTS as usize && len > 0 && total.saturating_add(len) <= MAX_DATA_BYTES as usize
