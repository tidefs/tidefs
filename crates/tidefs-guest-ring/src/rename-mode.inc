match flags { 0 => RenameMode::Replace, 1 => RenameMode::NoReplace, 2 => RenameMode::Exchange, _ => return Err(22) }
