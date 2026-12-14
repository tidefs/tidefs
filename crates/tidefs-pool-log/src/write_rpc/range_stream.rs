// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Reuse an authenticated socket, never its previous witness or grant check.
use super::{
    block_witness::{append_range, correlation, decode_block, range_offset, read_offer,
        response_len, DIGEST, RANGE_CALL, RANGE_REPLY, RANGE_REQUEST, REQUEST},
    wire::{bad, header, n, nz, server_id, HEADER},
    *,
};
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::{GrantOffer, Holder, Scope};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, time::Instant};
use tokio_rustls::{client::TlsStream, rustls::pki_types::UnixTime};

pub(super) const ALPN: &[u8] = b"tidefs-range-witness/1";
pub(super) const MAX_STREAMS: usize = 4;
const CALLS: u8 = 32;
const SERVER_IDLE: Duration = Duration::from_millis(175);
const CLIENT_IDLE: Duration = Duration::from_millis(100);
const CLIENT_AGE: Duration = Duration::from_secs(2);

fn certificate_window(leaf: &CertificateDer<'_>) -> io::Result<(u64, u64)> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let ([], cert) = X509Certificate::from_der(leaf.as_ref()).map_err(|_| denied())? else {
        return Err(denied());
    };
    let start = u64::try_from(cert.validity().not_before.timestamp()).map_err(|_| denied())?;
    let end = u64::try_from(cert.validity().not_after.timestamp()).map_err(|_| denied())?;
    Ok((start, end))
}

fn window(a: &CertificateDer<'_>, b: &CertificateDer<'_>) -> io::Result<(u64, u64)> {
    let (a0, a1) = certificate_window(a)?;
    let (b0, b1) = certificate_window(b)?;
    Ok((a0.max(b0), a1.min(b1)))
}

fn live((start, end): (u64, u64)) -> io::Result<()> {
    if !(start..=end).contains(&UnixTime::now().as_secs()) { return Err(denied()); }
    Ok(())
}

pub(super) struct Idle {
    id: u64,
    tls: TlsStream<TcpStream>,
    started: Instant,
    last_send: Instant,
    uses: u8,
    validity: (u64, u64),
}
impl Idle {
    fn reusable(&self, id: u64) -> bool {
        self.id == id && self.uses < CALLS && self.started.elapsed() < CLIENT_AGE
            && self.last_send.elapsed() < CLIENT_IDLE && live(self.validity).is_ok()
    }
}

impl Client {
    pub(super) async fn range_on_stream(
        &self, id: u64, h: &Holder, offer: GrantOffer, block: u64, count: usize,
        parked: &mut Option<Idle>,
    ) -> io::Result<Vec<[FrameRef; 2]>> {
        let saved = parked.take().filter(|s| s.reusable(id));
        let target = self.peer(id)?;
        let connector = self.range_tls.as_ref().ok_or_else(denied)?;
        if count < 2 { return Err(bad()); }
        range_offset(&self.domain, block, count)?;
        self.check_read_offer(h, offer)?;
        let (_credit, round) = self.admission()?;
        let (pin, view) = h.begin_read_view(offer.serial).map_err(|_| denied())?;
        let pin = ReadPin(Some(pin));
        if view != offer.view { return Err(denied()); }
        let mut stream = match saved {
            Some(stream) => stream,
            None => {
                let started = Instant::now();
                let tls = self.connect(id, target, connector, ALPN).await?;
                let Some([leaf]) = tls.get_ref().1.peer_certificates() else { return Err(denied()); };
                // The prototype only supports the sealed original route.
                if leaf != &target.leaf { return Err(denied()); }
                let validity = window(&self.leaf, leaf)?;
                Idle { id, tls, started, last_send: started, uses: 0, validity }
            }
        };
        live(stream.validity)?;
        let scope = offer.scope;
        let mut b = Vec::with_capacity(RANGE_REQUEST);
        b.extend(scope.dataset);
        for num in [id, target.incarnation.get(), offer.serial.get(), view.applied_index.get()] {
            b.extend(num.to_le_bytes());
        }
        b.extend(view.root_digest);
        b.extend(block.to_le_bytes());
        b.extend(self.domain.wire_root());
        b.extend((count as u64).to_le_bytes());
        let head = header(scope.pool, scope.holder, scope.incarnation, round, RANGE_CALL, b.len());
        let want = correlation(&head, &b);
        stream.last_send = Instant::now();
        stream.tls.write_all(&head).await?;
        stream.tls.write_all(&b).await?;
        stream.tls.flush().await?;
        let mut head = [0; HEADER];
        stream.tls.read_exact(&mut head).await?;
        let len = response_len(count);
        if head != header(scope.pool, server_id(id), target.incarnation, round, RANGE_REPLY, len) {
            return Err(bad());
        }
        let mut b = vec![0; len];
        stream.tls.read_exact(&mut b).await?;
        if b[..DIGEST] != want { return Err(bad()); }
        live(stream.validity)?;
        let refs = pin.0.as_ref().unwrap().publish_read(|| {
            b[DIGEST..].chunks_exact(2 * DIGEST).enumerate().map(|(i, data)| {
                decode_block(&self.domain, view.root_digest, block + i as u64, data)
            }).collect()
        }).map_err(|_| denied())?;
        stream.uses += 1;
        if stream.reusable(id) { *parked = Some(stream); }
        Ok(refs)
    }
}

impl Server {
    pub(super) async fn serve_range_stream(
        &self, s: &mut tokio_rustls::server::TlsStream<TcpStream>,
        leaf: CertificateDer<'static>, direct: bool, v: &Voter,
    ) -> io::Result<()> {
        if !direct || self.replacement_service.is_some() { return Err(denied()); }
        let scope = self.enrollment.iter().find(|row| {
            row.maximum == tidefs_delegation_rpc::Access::Read && row.holder.leaf == leaf
        })
            .ok_or_else(denied)?.holder.scope;
        let validity = window(&self.service_leaf, &leaf)?;
        let _stream = self.range_slots.try_acquire().map_err(|_| io::ErrorKind::WouldBlock)?;
        let mut previous = 0;
        for _ in 0..CALLS {
            let mut h = [0; HEADER];
            // No witness worker or read-check credit is held during idle.
            timeout(SERVER_IDLE, s.read_exact(&mut h)).await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            let round = nz(&h, 60)?;
            if round.get() <= previous || h != header(scope.pool, scope.holder,
                scope.incarnation, round, RANGE_CALL, RANGE_REQUEST)
            { return Err(bad()); }
            let mut b = [0; RANGE_REQUEST];
            s.read_exact(&mut b).await?;
            live(validity)?;
            let offer = read_offer(&self.domain, self.id, self.inc, scope, &b)?;
            let mut response = Vec::from(correlation(&h, &b));
            // Always spend a fresh quorum check, then check the serving slot
            // and exact grant/root together with the Pool selection.
            append_range(&self.domain, v, offer, n(&b, 80), n(&b, REQUEST),
                leaf.clone(), true, &mut response).await?;
            live(validity)?;
            let head = header(scope.pool, server_id(self.id), self.inc, round, RANGE_REPLY, response.len());
            s.write_all(&head).await?;
            s.write_all(&response).await?;
            s.flush().await?;
            previous = round.get();
        }
        s.shutdown().await
    }
}
