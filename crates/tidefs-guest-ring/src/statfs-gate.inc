if request_owner != owner { Some(13) } else if node != 1 && (node == 0 || credits.count(node) == 0) { Some(116) } else { None }
