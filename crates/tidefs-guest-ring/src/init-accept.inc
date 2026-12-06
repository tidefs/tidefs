{ let written = 80; out.body(&body[..64])?; out.header(written, errno)?; used.element(written)?; used.release()?; Ok(true) }
