if major > 7 { Kind::Propose } else if major == 7 && minor >= 38 { Kind::Accept } else { Kind::Decline }
