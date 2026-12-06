match usize::try_from(offset) { Ok(k) if k <= count => Ok(k), _ => Err(22) }
