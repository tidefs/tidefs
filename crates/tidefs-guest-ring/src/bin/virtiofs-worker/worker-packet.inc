{ let ok = msg.bytes == 4 && tag == *b"TFS1" && !msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC); if !ok { return Err(invalid("invalid worker handoff packet")); } }
