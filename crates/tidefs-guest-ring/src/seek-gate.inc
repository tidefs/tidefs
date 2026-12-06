if owner != request_owner { Some(13) } else if !held { Some(9) } else if padding != 0 || !matches!(whence, 3 | 4) || offset > i64::MAX as u64 { Some(22) } else { None }
