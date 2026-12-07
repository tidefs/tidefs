match result { Ok(_) => Reply::Ok(Vec::new()), Err(_) => Reply::IoError }
