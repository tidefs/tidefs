if request_owner != persona.owner { Some(13) } else if !view.is_writable() { Some(30) } else if !persona.grant.permits(Grant::CREATE) { Some(1) } else if parent != 1 { Some(20) } else { None }
