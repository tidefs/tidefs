// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest-owned credentials and the actual block adapter, shared by the voter and source cuts.
use super::*;
pub(super) struct GuestHolder {
    pub(super) c: Client,
    pub(super) h: Holder,
    idn: Identity,
}
impl GuestHolder {
    pub(super) fn read(
        f: &mut fs::File,
        dir: &Path,
        holder: u8,
        roster: &(RootCertStore, [Peer; 3]),
    ) -> Arc<Self> {
        let (roots, peers) = roster;
        let scope = Scope {
            pool: [41; 16],
            dataset: [42; 16],
            holder: [holder; 16],
            incarnation: Nz::MIN,
        };
        let me: CertificateDer = get(f).into();
        let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(f)).into();
        let chain = vec![me];
        Arc::new(Self {
            idn: Identity::new(roots.clone(), chain.clone(), key.clone_key()).unwrap(),
            h: Holder::start(dir, scope, roots.clone(), chain.clone(), key.clone_key()).unwrap(),
            c: Client::new(
                Domain::empty_volume(scope.pool, scope.dataset),
                peers.clone(),
                roots.clone(),
                chain,
                key,
            )
            .unwrap(),
        })
    }
    pub(super) fn device(
        self: &Arc<Self>,
        id: u64,
        o: GrantOffer,
        cache: Arc<VolumeCache>,
        confirm: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> thread::JoinHandle<io::Result<()>> {
        let gids = ["TIDEFS_TEST_LOCAL_RC_GID", "TIDEFS_TEST_REMOTE_RC_GID"].map(|n| {
            std::env::var(n)
                .unwrap()
                .parse::<Ipv6Addr>()
                .unwrap()
                .octets()
        });
        let owner = self.clone();
        thread::spawn(move || {
            run_peer_read_device(
                ReaderDevice {
                    client: &owner.c,
                    holder: &owner.h,
                    offer: o,
                    cache: &cache,
                    first: id,
                },
                PeerSource {
                    scope: Scope {
                        holder: [45; 16],
                        ..o.scope
                    },
                    addr: ([192, 0, 2, 4], 19302).into(),
                    name: "localhost",
                    gids,
                    local_identity: &owner.idn,
                },
                Arc::new(AtomicBool::new(false)),
                confirm,
            )
        })
    }
}
