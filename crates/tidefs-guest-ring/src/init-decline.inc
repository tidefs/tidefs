{ let written = 16; out.header(written, errno)?; used.element(written)?; used.release()?; Ok(false) }
