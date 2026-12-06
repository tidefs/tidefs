if request_owner != owner { Some(13) } else if !held { Some(9) } else if padding != 0 || flags > 1 { Some(22) } else { None }
