// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Source side of one authenticated, receiver-selected RC frame request.
use super::{block_witness, denied, Client};
use std::io;
use tidefs_canonical_frame::{encode_into, MAX_PAYLOAD};
use tidefs_delegation_rpc::{
    authority::{pairing::Lookup, ReadPair},
    GrantOffer, Holder, Scope, VolumeCache,
};
use tidefs_pool_runtime::PoolRuntime;
use tidefs_rdma_stage::peer::{
    DemandEndpoint, DemandPeer, Identity, IncomingDemand, PeerFlight, PreparedSend, Role, SendError,
};
use tokio::runtime::Handle;

/// The owner installs the read grant and its verified map, provisions the sink
/// scope and fabric route, and bounds/supervises accepted connections.
pub struct FrameSource<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub sink: Scope,
    pub cache: &'a VolumeCache,
    pub identity: &'a Identity,
    pub gids: [[u8; 16]; 2],
}
/// A peer source holding an independently provisioned canonical Pool replica.
/// The member reader is not authority: every demand checks the current pair,
/// a voter witness, and the local immutable root before touching the payload.
pub struct CanonicalFrameSource<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub sink: Scope,
    pub pool: &'a PoolRuntime,
    pub path: &'a str,
    pub identity: &'a Identity,
    pub gids: [[u8; 16]; 2],
}
/// One posted SEND, not yet observed complete. A local completion permits
/// retiring this use; it does not attest to publication at the sink.
#[must_use = "retain the flight until its local SEND completion"]
pub struct PostedFrame<'a> {
    pub flight: PeerFlight<'a>,
    pub ordinal: u64,
    pub voter: u64,
    pub loaded_from_voter: bool,
}
/// Only `NoPair` means that a voter checked the request and found no pair.
/// Neither that decision nor a lookup or transfer error permits a return.
#[derive(Debug)]
pub enum FrameSourceError {
    NoPair {
        voter: u64,
    },
    Lookup(io::Error),
    /// The source did not enter the provider's SEND. Its peer must still
    /// drain any receive it posted independently.
    NotPosted(io::Error),
    /// The provider returned an error during SEND. Preserve the source grant.
    Uncertain(io::Error),
}
impl std::fmt::Display for FrameSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPair { voter } => write!(f, "voter {voter} found no current read pair"),
            Self::Lookup(e) => write!(f, "read pair not established: {e}"),
            Self::NotPosted(e) => write!(f, "frame refused before SEND: {e}"),
            Self::Uncertain(e) => write!(f, "frame SEND not confirmed: {e}"),
        }
    }
}
impl std::error::Error for FrameSourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoPair { .. } => None,
            Self::Lookup(e) | Self::NotPosted(e) | Self::Uncertain(e) => Some(e),
        }
    }
}
impl<'a> FrameSource<'a> {
    /// Serve a request already read over leaf-pinned TLS. Even a resident frame
    /// needs a new authority snapshot. `first` is a voter hint, never a saved
    /// pair. Run on a blocking thread with a live runtime driving control RPCs.
    pub fn start_send(
        &self,
        rt: &Handle,
        first: u64,
        req: IncomingDemand,
    ) -> Result<PostedFrame<'a>, FrameSourceError> {
        let (voter, pair) = live_pair(self.client, self.holder, self.offer, self.sink, rt, first)?;
        let peer = DemandPeer {
            holder: self.holder,
            pair: &pair,
            identity: self.identity,
            gids: self.gids,
            cache: self.cache,
        };
        let mut loaded = false;
        let (ordinal, send) = req
            .prepare_send_with(&peer, |r| {
                rt.block_on(self.client.warm_inline_frame(
                    voter,
                    self.cache,
                    self.holder,
                    self.offer.serial,
                    r,
                ))?;
                loaded = true;
                Ok(())
            })
            .map_err(FrameSourceError::NotPosted)?;
        post(send, ordinal, voter, loaded)
    }
}

fn live_pair(
    client: &Client,
    holder: &Holder,
    offer: GrantOffer,
    sink: Scope,
    rt: &Handle,
    first: u64,
) -> Result<(u64, ReadPair), FrameSourceError> {
    client
        .check_read_offer(holder, offer)
        .map_err(FrameSourceError::Lookup)?;
    let (voter, pair) = rt
        .block_on(client.locate_read_pair_outcome(
            first,
            Lookup {
                own: offer,
                other: sink,
                side: Role::Source,
            },
        ))
        .map_err(FrameSourceError::Lookup)?;
    Ok((voter, pair.ok_or(FrameSourceError::NoPair { voter })?))
}

fn post(
    send: PreparedSend<'_>,
    ordinal: u64,
    voter: u64,
    loaded_from_voter: bool,
) -> Result<PostedFrame<'_>, FrameSourceError> {
    Ok(PostedFrame {
        flight: send.post().map_err(|e| match e {
            SendError::NotPosted(e) => FrameSourceError::NotPosted(e),
            SendError::Uncertain(e) => FrameSourceError::Uncertain(e),
        })?,
        ordinal,
        voter,
        loaded_from_voter,
    })
}

impl<'a> CanonicalFrameSource<'a> {
    /// A frame demand carries no payload selection authority. Reconstruct the
    /// containing block and check the ordinal against the trusted geometry.
    pub fn start_send(
        &self,
        rt: &Handle,
        first: u64,
        req: IncomingDemand,
    ) -> Result<PostedFrame<'a>, FrameSourceError> {
        let ordinal = req.ordinal();
        let block = ordinal / 2;
        let part = (ordinal % 2) as usize;
        let d = &self.client.domain;
        block_witness::offset(d, block).map_err(FrameSourceError::NotPosted)?;
        let (voter, pair) = live_pair(self.client, self.holder, self.offer, self.sink, rt, first)?;
        let references = rt
            .block_on(
                self.client
                    .canonical_block_witness(voter, self.holder, self.offer, block),
            )
            .map_err(FrameSourceError::Lookup)?;
        let reference = references[part];
        let endpoint = DemandEndpoint {
            holder: self.holder,
            pair: &pair,
            identity: self.identity,
            gids: self.gids,
        };
        let send = req
            .prepare_witnessed_send(&endpoint, reference, |frame| {
                let vol = self.pool.open_volume(self.path).map_err(io::Error::other)?;
                let id = vol.dataset_id();
                let geometry = vol.geometry();
                if self.pool.pool().pool_guid() != d.pool
                    || id.as_bytes() != &d.dataset
                    || geometry.capacity_bytes != d.volume_bytes
                    || geometry.block_size_bytes != tidefs_delegation_rpc::INLINE_BLOCK_BYTES as u32
                    || self
                        .pool
                        .dataset_root(id)
                        .is_none_or(|r| r.digest != self.offer.view.root_digest)
                {
                    return Err(denied());
                }
                let bytes = vol
                    .read_blocks(self.pool, block, 1)
                    .map_err(io::Error::other)?;
                let fragment = bytes.chunks(MAX_PAYLOAD).nth(part).ok_or_else(denied)?;
                encode_into(reference.key, fragment, frame)
                    .map_err(|_| denied())
                    .map(|_| ())
            })
            .map_err(FrameSourceError::NotPosted)?;
        post(send, ordinal, voter, false)
    }
}
