resolved.and_then(|(id, entry)| if credits.grant(id).is_ok() { Ok(entry) } else { Err(12) })
