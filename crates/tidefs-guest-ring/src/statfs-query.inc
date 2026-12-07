{ let refused: Option<i32> = include!("statfs-gate.inc"); match refused { Some(errno) => Err(errno), None => view.space().map_err(|_| 5) } }
