if slots < limit && last < u64::MAX { Some(last + 1) } else { None }
