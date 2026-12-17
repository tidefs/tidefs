// QA-only instrumentation. Write records after the mounted requests drain.
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Trace {
    path: PathBuf,
    zero: Instant,
    rows: Mutex<Vec<(u64, &'static str, u128)>>,
}

static TRACE: OnceLock<Option<Trace>> = OnceLock::new();

fn trace() -> Option<&'static Trace> {
    TRACE.get_or_init(|| std::env::var_os("TIDEFS_QA_SCAN_STAGES").map(|path| Trace {
        path: path.into(), zero: Instant::now(), rows: Mutex::new(Vec::with_capacity(65_536)),
    })).as_ref()
}

pub fn mark(inode: u64, event: &'static str) {
    if let Some(trace) = trace() {
        let stamp = trace.zero.elapsed().as_nanos();
        trace.rows.lock().unwrap().push((inode, event, stamp));
    }
}

pub fn drain() {
    if let Some(trace) = trace() {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&trace.path).unwrap();
        let mut out = BufWriter::new(file);
        for (inode, tag, ns) in trace.rows.lock().unwrap().drain(..) {
            writeln!(out, "{inode} {tag} {ns}").unwrap();
        }
        out.flush().unwrap();
    }
}
