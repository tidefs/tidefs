if offered_flags & 4194304 != 0 { body[12..16].copy_from_slice(&4194304u32.to_le_bytes()); body[28..30].copy_from_slice(&1u16.to_le_bytes()); }
