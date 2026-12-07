{ if *fenced { return Err(closed()); } *fenced = true; let value = work()?; *fenced = false; Ok(value) }
