if request_owner != owner { Some(13) } else if !matches!(read_flags, 0 | 2) || flags != 0 { Some(95) } else if !held { Some(9) } else { None }
