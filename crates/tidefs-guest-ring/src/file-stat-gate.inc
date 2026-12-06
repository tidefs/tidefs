if request_owner != owner { Some(13) } else if flags != 0 { Some(95) } else if node == 0 || refs == 0 { Some(116) } else { None }
