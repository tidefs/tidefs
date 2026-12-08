// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Separate reader bootstrap: only its own secret, trust root, volume identity and voter routes.
use super::*;
pub(super) fn report(name: &str, text: String) {
    fs::write("report.tmp", text).unwrap();
    fs::rename("report.tmp", name).unwrap()
}
pub(super) async fn report_from(path: &Path, ch: &mut Child) -> String {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(s) = fs::read_to_string(path) {
                return s;
            }
            if let Some(status) = ch.try_wait().unwrap() {
                let log = fs::read_to_string(path.with_file_name("reader.log")).unwrap_or_default();
                panic!("holder exited before {path:?}: {status}\n{log}")
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("holder report timed out")
}

pub(super) fn reader_credentials() -> (Domain, RootCertStore, Cred, [Peer; 3]) {
    let mut input = std::io::stdin().lock();
    let d = serde_json::from_slice(&get(&mut input)).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(get(&mut input).into()).unwrap();
    let cert: CertificateDer = get(&mut input).into();
    let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(&mut input)).into();
    let peers = std::array::from_fn(|_| {
        peer(
            String::from_utf8(get(&mut input)).unwrap().parse().unwrap(),
            1,
            get(&mut input).into(),
        )
    });
    (d, roots, Cred { cert, key }, peers)
}
pub(super) fn configured_reader() -> (Holder, Client) {
    let (d, roots, Cred { cert, key }, peers) = reader_credentials();
    let h = Holder::start(
        Path::new("."),
        reader_scope_for(&d),
        roots.clone(),
        vec![cert.clone()],
        key.clone_key(),
    )
    .unwrap();
    let client = Client::new(d, peers, roots, vec![cert], key).unwrap();
    (h, client)
}
pub(super) fn spawn_reader(
    d: &Path,
    entry: &str,
    gate: &str,
    ca: &CertificateDer,
    cred: &Cred,
    trio: &Trio,
) -> Worker {
    let mut process = Worker(Some(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", entry])
            .env(gate, "1")
            .current_dir(d)
            .stdin(Stdio::piped())
            .stdout(fs::File::create(d.join("reader.log")).unwrap())
            .spawn()
            .unwrap(),
    ));
    let ch = process.0.as_mut().unwrap();
    let pipe = ch.stdin.as_mut().unwrap();
    put(pipe, &serde_json::to_vec(&trio.domain).unwrap());
    put(pipe, ca);
    put(pipe, &cred.cert);
    put(pipe, cred.key.secret_der());
    for p in &trio.service {
        put(pipe, p.addr.to_string().as_bytes());
        put(pipe, &p.leaf)
    }
    pipe.flush().unwrap();
    process
}

pub(super) async fn retry<T>(mut call: impl AsyncFnMut(u64) -> std::io::Result<T>) -> (u64, T) {
    timeout(Duration::from_secs(16), async {
        loop {
            for id in 1..=3 {
                if let Ok(r) = call(id).await {
                    return (id, r);
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("no serving majority")
}
