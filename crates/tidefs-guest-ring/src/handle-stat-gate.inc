match flags { 1 => { if request_owner != owner { Some(13) } else if !handles.holds(node, fh) { Some(9) } else { None } }, _ => include!("file-stat-gate.inc") }
