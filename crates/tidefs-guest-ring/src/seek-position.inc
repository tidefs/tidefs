if offset >= size { Err(6) } else if whence == 3 { Ok(offset) } else { Ok(size) }
