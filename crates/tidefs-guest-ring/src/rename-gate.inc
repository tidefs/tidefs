if request_owner != persona.owner { Some(13) } else if !view.is_writable() { Some(30) } else if !persona.grant.permits(Grant::RENAME) { Some(1) } else { None }
