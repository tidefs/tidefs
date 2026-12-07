match whence { 3 => Some(FileRegion::Data), 4 => Some(FileRegion::Hole), _ => None }
