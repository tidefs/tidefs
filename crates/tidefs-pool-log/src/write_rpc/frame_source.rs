// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Source side of one authenticated, receiver-selected RC frame request.
use super::Client;
use std::io;
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, Access, GrantOffer, Holder, Scope, VolumeCache,
};
use tidefs_rdma_stage::peer::{DemandPeer, Identity, IncomingDemand, Role};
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
/// Evidence of a matched local SEND completion, not a remote publication.
#[derive(Debug)]
pub struct SentFrame {
    pub ordinal: u64,
    pub voter: u64,
    pub loaded_from_voter: bool,
}
/// Only `NoPair` means that a voter checked the request and found no pair.
/// Neither that decision nor a lookup or transfer error permits a return.
#[derive(Debug)]
pub enum FrameSourceError {
    NoPair { voter: u64 },
    Lookup(io::Error),
    Transfer(io::Error),
}
impl std::fmt::Display for FrameSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPair { voter } => write!(f, "voter {voter} found no current read pair"),
            Self::Lookup(e) => write!(f, "read pair not established: {e}"),
            Self::Transfer(e) => write!(f, "frame transfer: {e}"),
        }
    }
}
impl std::error::Error for FrameSourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoPair { .. } => None,
            Self::Lookup(e) | Self::Transfer(e) => Some(e),
        }
    }
}
impl FrameSource<'_> {
    /// Serve a request already read over leaf-pinned TLS. Even a resident frame
    /// needs a new authority snapshot. `first` is a voter hint, never a saved
    /// pair. Run on a blocking thread with a live runtime driving control RPCs.
    pub fn serve(
        &self,
        rt: &Handle,
        first: u64,
        req: IncomingDemand,
    ) -> Result<SentFrame, FrameSourceError> {
        let (scope, leaf) = self.holder.principal();
        if self.offer.scope != scope || self.offer.mode != Access::Read || leaf != &self.client.leaf
        {
            return Err(FrameSourceError::Lookup(super::denied()));
        }
        let (voter, pair) = rt
            .block_on(self.client.locate_read_pair_outcome(
                first,
                Lookup {
                    own: self.offer,
                    other: self.sink,
                    side: Role::Source,
                },
            ))
            .map_err(FrameSourceError::Lookup)?;
        let pair = pair.ok_or(FrameSourceError::NoPair { voter })?;
        let peer = DemandPeer {
            holder: self.holder,
            pair: &pair,
            identity: self.identity,
            gids: self.gids,
            cache: self.cache,
        };
        let mut loaded = false;
        let ordinal = req
            .serve_with(&peer, |r| {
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
            .map_err(FrameSourceError::Transfer)?;
        Ok(SentFrame {
            ordinal,
            voter,
            loaded_from_voter: loaded,
        })
    }
}
