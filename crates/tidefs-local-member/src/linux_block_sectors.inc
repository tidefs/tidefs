if bytes != 0 && bytes % 4096 == 0 && bytes <= i64::MAX as u64 { Some(bytes / 512) } else { None }
