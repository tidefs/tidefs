if request_owner != owner { Some(13) } else if !view.is_writable() { Some(30) } else if node != 1 { Some(20) } else { None }
