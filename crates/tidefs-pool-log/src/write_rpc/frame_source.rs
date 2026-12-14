// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Source side of one authenticated, receiver-selected RC frame request.
use super::{block_witness, denied, Client, Voter};
use std::io;
use tidefs_canonical_frame::{encode_into, MAX_PAYLOAD};
use tidefs_delegation_rpc::{
    authority::{pairing::Lookup, ReadPair},
    GrantOffer, Holder, Scope,
};
use tidefs_rdma_stage::peer::{
    DemandEndpoint, Identity, IncomingDemand, PeerFlight, PreparedSend, Role, SendError,
};
use tokio::runtime::Handle;

/// A registered source holder colocated with a voter that already owns the
/// canonical Pool. Its local replica supplies bytes, never authority.
pub struct CanonicalFrameSource<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub sink: Scope,
    pub voter: &'a Voter,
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
}
/// Only `NoPair` means that a voter checked the request and found no pair.
/// Neither that decision nor a lookup or transfer error permits a return.
#[derive(Debug)]
pub enum FrameSourceError {
    NoPair {
        voter: u64,
    },
    Lookup(io::Error),
    Witness {
        first: u64,
        block: u64,
        cause: io::Error,
    },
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
            Self::Lookup(e) => write!(f, "read pair not confirmed before SEND: {e}"),
            Self::Witness { first, block, cause } => write!(
                f, "block witness not confirmed for block {block} (starting at voter {first}): {cause}"
            ),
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
            Self::Witness { cause, .. } => Some(cause),
        }
    }
}
async fn live_pair(
    client: &Client,
    holder: &Holder,
    offer: GrantOffer,
    sink: Scope,
    first: u64,
) -> Result<(u64, ReadPair), FrameSourceError> {
    client
        .check_read_offer(holder, offer)
        .map_err(FrameSourceError::Lookup)?;
    let (voter, pair) = client
        .locate_read_pair_outcome(
            first,
            Lookup {
                own: offer,
                other: sink,
                side: Role::Source,
            },
        )
        .await
        .map_err(FrameSourceError::Lookup)?;
    Ok((voter, pair.ok_or(FrameSourceError::NoPair { voter })?))
}

fn post(
    send: PreparedSend<'_>,
    ordinal: u64,
    voter: u64,
) -> Result<PostedFrame<'_>, FrameSourceError> {
    Ok(PostedFrame {
        flight: send.post().map_err(|e| match e {
            SendError::NotPosted(e) => FrameSourceError::NotPosted(e),
            SendError::Uncertain(e) => FrameSourceError::Uncertain(e),
        })?,
        ordinal,
        voter,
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
        let at = block_witness::offset(d, block).map_err(FrameSourceError::NotPosted)?;
        let deadline = req.control_deadline().into();
        let (voter, pair, references) = rt.block_on(async {
            let (pair_voter, pair) = tokio::time::timeout_at(
                deadline,
                live_pair(self.client, self.holder, self.offer, self.sink, first),
            )
            .await
            .map_err(|_| FrameSourceError::Lookup(io::ErrorKind::TimedOut.into()))??;
            // Only a transport interruption can advance the exact read-only
            // witness request. No provider resource has been set up yet.
            let (voter, references) = tokio::time::timeout_at(
                deadline,
                self.client.probe_read_roster(pair_voter, |id| {
                    self.client.canonical_block_witness(id, self.holder, self.offer, block)
                }),
            )
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
            .map_err(|cause| FrameSourceError::Witness {
                first: pair_voter,
                block,
                cause,
            })?;
            Ok::<_, FrameSourceError>((voter, pair, references))
        })?;
        let reference = references[part];
        let endpoint = DemandEndpoint {
            holder: self.holder,
            pair: &pair,
            identity: self.identity,
            gids: self.gids,
        };
        let send = req
            .prepare_witnessed_send(&endpoint, reference, |frame| {
                let bytes = self.voter.stage_canonical_block(
                    d,
                    self.offer,
                    at,
                    pair.source().1.as_ref(),
                )?;
                let fragment = bytes.chunks(MAX_PAYLOAD).nth(part).ok_or_else(denied)?;
                encode_into(reference.key, fragment, frame)
                    .map_err(|_| denied())
                    .map(|_| ())
            })
            .map_err(FrameSourceError::NotPosted)?;
        post(send, ordinal, voter)
    }
}
