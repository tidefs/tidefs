u64::from(size).min(u64::from(file_bytes).saturating_sub(offset))
