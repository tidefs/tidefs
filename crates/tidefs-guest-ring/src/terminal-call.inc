match previous { None => TerminalStep::Wait, Some(old) if old == index => TerminalStep::Reject, Some(_) => TerminalStep::Done }
