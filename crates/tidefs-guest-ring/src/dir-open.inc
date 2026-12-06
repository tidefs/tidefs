if request_owner != owner { Some(13) } else if node != 1 { Some(20) } else if flags & 3 != 0 { Some(21) } else if flags & !mask != 0 || extra != 0 { Some(95) } else { None }
