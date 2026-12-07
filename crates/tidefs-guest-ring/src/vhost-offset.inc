if base <= addr && 0 < span && span <= size && addr - base <= size - span { Some(addr - base) } else { None }
