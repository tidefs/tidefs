if self.rows.len() < self.limit { create(self) } else { Err(12) }
