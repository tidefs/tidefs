{ let next = include!("lookup-grant.inc").ok_or(12)?; let result = op()?; *row = next; Ok(result) }
