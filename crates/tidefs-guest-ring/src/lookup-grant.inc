if id != 0 && old < u64::MAX && (old > 0 || slots < limit) { Some(old + 1) } else { None }
