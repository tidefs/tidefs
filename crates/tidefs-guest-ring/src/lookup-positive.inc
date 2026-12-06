{ let written = 144; out.entry(entry)?; out.header(written, errno)?; used.element(written)?; used.release()?; Ok(()) }
