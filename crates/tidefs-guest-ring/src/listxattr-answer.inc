match (valid, size == 0) { (false, _) => Err(5), (true, true) => Ok(Some([0; 8])), (true, false) => Ok(None) }
