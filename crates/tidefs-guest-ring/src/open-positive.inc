{ let written = 32; out.body(&body)?; out.header(written, errno)?; used.element(written)?; used.release()?; Ok(()) }
