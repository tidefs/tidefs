// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Quorum control framing. The caller checks the TLS identity before `read`.
use crate::{block_learner::LEARNER, BlockLearner, Domain, Id, LogNode, Types, E, MAX_BATCH, MAX_PAYLOAD};
use openraft::{
    raft::{AppendEntriesRequest, AppendEntriesResponse, VoteRequest, VoteResponse},
    CommittedLeaderId, EntryPayload, Membership, Vote,
};
use std::{collections::BTreeSet, io};
use crate::block_replacement;
use tidefs_membership_epoch::{block_cutover::{BlockReplacement, BlockVoting}, MemberId};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) const VOTE: u16 = 0x0201;
pub(super) const APPEND: u16 = 0x0203;
pub(super) const LEARNER_FRONTIER: u16 = 0x0205;
pub(super) const FILESYSTEM_SEAT: u16 = 0x0207;
const HEADER: usize = 84;
const BODY_LIMIT: usize = 384 * 1024;
pub(super) fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid voter record")
}
#[derive(Clone, Copy)]
pub(super) struct Stamp {
    pub kind: u16,
    pub round: u64,
    pub term: u64,
}
#[derive(Clone, Copy)]
pub(super) struct Sender {
    pub id: u64,
    pub incarnation: u64,
}
fn header(d: &Domain, from: Sender, s: Stamp, len: usize) -> io::Result<[u8; HEADER]> {
    if !(VOTE..=FILESYSTEM_SEAT + 1).contains(&s.kind)
        || s.round == 0
        || s.term == 0
        || !(48..=BODY_LIMIT).contains(&len)
    {
        return Err(bad());
    }
    let mut h = [0; HEADER];
    h[..4].copy_from_slice(b"TDRP");
    h[4..6].copy_from_slice(&1u16.to_le_bytes());
    h[8..10].copy_from_slice(&s.kind.to_le_bytes());
    h[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
    h[16..20].copy_from_slice(&(len as u32).to_le_bytes());
    h[20..36].copy_from_slice(&d.pool);
    h[36..44].copy_from_slice(&from.id.to_le_bytes());
    h[52..60].copy_from_slice(&from.incarnation.to_le_bytes());
    h[60..68].copy_from_slice(&s.round.to_le_bytes());
    h[68..76].copy_from_slice(&s.term.to_le_bytes());
    h[76..].copy_from_slice(&1u64.to_le_bytes());
    Ok(h)
}
// The TLS stream stays open between frames. The terminator replaces
// close_notify as the authenticated end of this exact length-delimited frame.
const END: [u8; 4] = *b"TEND";

pub(crate) fn peer_root(domain: &Domain, roster: Option<[u8; 32]>) -> [u8; 32] {
    let root = domain.wire_root();
    let Some(roster) = roster else { return root };
    let mut h = blake3::Hasher::new_derive_key("TideFS authenticated fixed block peer domain");
    h.update(&root);
    h.update(&roster);
    *h.finalize().as_bytes()
}

pub(super) async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    d: &Domain,
    peer_root: &[u8; 32],
    from: Sender,
    s: Stamp,
    payload: &[u8],
) -> io::Result<()> {
    let h = header(d, from, s, 48 + payload.len())?;
    stream.write_all(&h).await?;
    stream.write_all(&d.dataset).await?;
    stream.write_all(peer_root).await?;
    stream.write_all(payload).await?;
    stream.write_all(&END).await?;
    stream.flush().await
}
pub(super) async fn read(
    stream: &mut (impl AsyncRead + Unpin),
    d: &Domain,
    peer_root: &[u8; 32],
    from: Sender,
    reply: Option<Stamp>,
) -> io::Result<(Stamp, Vec<u8>)> {
    let mut h = [0; HEADER];
    stream.read_exact(&mut h).await?;
    let n = u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize;
    let st = Stamp {
        kind: u16::from_le_bytes(h[8..10].try_into().unwrap()),
        round: u64::from_le_bytes(h[60..68].try_into().unwrap()),
        term: u64::from_le_bytes(h[68..76].try_into().unwrap()),
    };
    if h != header(d, from, st, n)?
        || match reply {
            Some(r) => st.kind != r.kind + 1 || st.round != r.round || st.term != r.term,
            None => !matches!(st.kind, VOTE | APPEND | LEARNER_FRONTIER | FILESYSTEM_SEAT),
        }
    {
        return Err(bad());
    }
    let mut view = [0; 48];
    stream.read_exact(&mut view).await?;
    if view[..16] != d.dataset || view[16..] != *peer_root {
        return Err(bad());
    }
    let mut b = vec![0; n - 48];
    stream.read_exact(&mut b).await?;
    let mut end = [0; END.len()];
    stream.read_exact(&mut end).await?;
    if end != END {
        return Err(bad());
    }
    Ok((st, b))
}
fn num(b: &mut Vec<u8>, n: u64) {
    b.extend(n.to_le_bytes())
}
fn vote(b: &mut Vec<u8>, v: Vote<u64>) {
    num(b, v.leader_id.term);
    num(b, v.leader_id.voted_for().unwrap_or_default());
    b.push(u8::from(v.committed));
}
fn id(b: &mut Vec<u8>, i: Id) {
    num(b, i.leader_id.term);
    num(b, i.index)
}
fn opt(b: &mut Vec<u8>, i: Option<Id>) {
    b.push(u8::from(i.is_some()));
    if let Some(i) = i {
        id(b, i)
    }
}
struct Body<'a>(&'a [u8]);
impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(bad)?;
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn flag(&mut self) -> io::Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(bad()),
        }
    }
    fn num(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn id(&mut self) -> io::Result<Id> {
        let t = self.num()?;
        let i = self.num()?;
        if (i == 0) != (t == 0) || i == u64::MAX {
            return Err(bad());
        }
        Ok(Id::new(CommittedLeaderId::new(t, 0), i))
    }
    fn opt(&mut self) -> io::Result<Option<Id>> {
        if self.flag()? {
            Ok(Some(self.id()?))
        } else {
            Ok(None)
        }
    }
    fn vote(&mut self) -> io::Result<Vote<u64>> {
        let t = self.num()?;
        let n = self.num()?;
        let c = self.flag()?;
        if n == 0 && t == 0 && !c {
            return Ok(Vote::default());
        }
        if !(1..=LEARNER).contains(&n) || t == 0 {
            return Err(bad());
        }
        Ok(if c {
            Vote::new_committed(t, n)
        } else {
            Vote::new(t, n)
        })
    }
    fn done(self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(bad())
        }
    }
}
pub(super) fn vote_req(m: &VoteRequest<u64>) -> Vec<u8> {
    let mut b = Vec::new();
    vote(&mut b, m.vote);
    opt(&mut b, m.last_log_id);
    b
}
pub(super) fn get_vote(data: &[u8], term: u64) -> io::Result<VoteRequest<u64>> {
    let mut b = Body(data);
    let v = b.vote()?;
    let last = b.opt()?;
    if v.leader_id.term != term || v.committed || last.is_some_and(|l| l.leader_id.term > term) {
        return Err(bad());
    }
    b.done()?;
    Ok(VoteRequest::new(v, last))
}
pub(super) fn vote_resp(m: &VoteResponse<u64>) -> Vec<u8> {
    let mut b = Vec::new();
    vote(&mut b, m.vote);
    opt(&mut b, m.last_log_id);
    b.push(u8::from(m.vote_granted));
    b
}
pub(super) fn get_vote_resp(data: &[u8]) -> io::Result<VoteResponse<u64>> {
    let mut b = Body(data);
    let v = b.vote()?;
    let last = b.opt()?;
    let yes = b.flag()?;
    b.done()?;
    Ok(VoteResponse::new(v, last, yes))
}
pub(crate) const ENTRY_LIMIT: usize = 16 + 1 + 4 + MAX_PAYLOAD;

pub(crate) fn put_entry(d: &Domain, e: &E, b: &mut Vec<u8>) -> io::Result<()> {
    if !d.valid_entry(e) {
        return Err(bad());
    }
    id(b, e.log_id);
    match &e.payload {
        EntryPayload::Membership(m) => match m.get_node(&LEARNER) {
            None if d.filesystem => {
                b.push(0);
                for slot in 1..=3 {
                    let Some(LogNode::Filesystem(seat)) = m.get_node(&slot) else {
                        return Err(bad());
                    };
                    b.extend(seat.encode());
                }
            }
            None => b.push(0),
            Some(LogNode::Learner(candidate)) => {
                match block_replacement::voting_of(m).ok_or_else(bad)? {
                    BlockVoting::Original => b.push(3),
                    BlockVoting::Joint(r) => b.extend([4, r.retiring().0 as u8]),
                    BlockVoting::Successor(r) => b.extend([5, r.retiring().0 as u8]),
                }
                let offset = b.len();
                b.extend([0; 2]);
                candidate.encode(b);
                let size = (b.len() - offset - 2) as u16;
                b[offset..offset + 2].copy_from_slice(&size.to_le_bytes());
            }
            _ => return Err(bad()),
        },
        EntryPayload::Blank => b.push(1),
        EntryPayload::Normal(r) => {
            b.push(2);
            b.extend((r.payload.len() as u32).to_le_bytes());
            b.extend(&r.payload)
        }
    }
    Ok(())
}

fn entry(d: &Domain, b: &mut Body<'_>) -> io::Result<E> {
    let i = b.id()?;
    let payload = match b.byte()? {
        0 if d.filesystem => {
            let mut nodes = std::collections::BTreeMap::new();
            for slot in 1..=3 {
                let seat = crate::FilesystemSeat::decode(b.take(crate::FilesystemSeat::LEN)?)?;
                nodes.insert(slot, LogNode::Filesystem(seat));
            }
            EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], nodes))
        }
        0 => EntryPayload::Membership(Membership::new(vec![BTreeSet::from([1, 2, 3])], ())),
        1 => EntryPayload::Blank,
        2 => {
            let len = u32::from_le_bytes(b.take(4)?.try_into().unwrap()) as usize;
            if len > MAX_PAYLOAD {
                return Err(bad());
            }
            EntryPayload::Normal(crate::Record {
                domain: d.clone(),
                payload: b.take(len)?.to_vec(),
            })
        }
        tag @ 3..=5 => {
            let voting = if tag == 3 {
                BlockVoting::Original
            } else {
                let seat = BlockReplacement::new(MemberId(b.byte()?.into())).ok_or_else(bad)?;
                if tag == 4 { BlockVoting::Joint(seat) } else { BlockVoting::Successor(seat) }
            };
            let len = u16::from_le_bytes(b.take(2)?.try_into().unwrap()) as usize;
            let candidate = BlockLearner::decode(b.take(len)?)?;
            EntryPayload::Membership(block_replacement::member_record(voting, candidate))
        }
        _ => return Err(bad()),
    };
    let e = E { log_id: i, payload };
    if !d.valid_entry(&e) {
        return Err(bad());
    }
    Ok(e)
}

pub(crate) fn decode_entry(d: &Domain, bytes: &[u8]) -> io::Result<E> {
    let mut b = Body(bytes);
    let e = entry(d, &mut b)?;
    b.done()?;
    Ok(e)
}

pub(super) fn append_req(d: &Domain, m: &AppendEntriesRequest<Types>) -> io::Result<Vec<u8>> {
    if m.entries.len() > MAX_BATCH {
        return Err(bad());
    }
    let mut b = Vec::new();
    vote(&mut b, m.vote);
    opt(&mut b, m.prev_log_id);
    opt(&mut b, m.leader_commit);
    b.push(m.entries.len() as u8);
    for e in &m.entries {
        put_entry(d, e, &mut b)?;
    }
    Ok(b)
}
pub(super) fn get_append(
    d: &Domain,
    data: &[u8],
    term: u64,
) -> io::Result<AppendEntriesRequest<Types>> {
    let mut b = Body(data);
    let v = b.vote()?;
    let prev = b.opt()?;
    let commit = b.opt()?;
    let n = b.byte()? as usize;
    if n > MAX_BATCH
        || v.leader_id.term != term
        || !v.committed
        || [prev, commit]
            .into_iter()
            .flatten()
            .any(|i| i.leader_id.term > term)
    {
        return Err(bad());
    }
    let mut entries = Vec::with_capacity(n);
    let mut last = prev;
    for _ in 0..n {
        let e = entry(d, &mut b)?;
        let i = e.log_id;
        if i.index != last.map_or(0, |p| p.index + 1)
            || i.leader_id.term > term
            || last.is_some_and(|p| p.leader_id.term > i.leader_id.term)
        {
            return Err(bad());
        }
        entries.push(e);
        last = Some(i)
    }
    b.done()?;
    Ok(AppendEntriesRequest {
        vote: v,
        prev_log_id: prev,
        entries,
        leader_commit: commit,
    })
}
pub(super) fn app_resp(r: AppendEntriesResponse<u64>) -> Vec<u8> {
    let mut b = vec![];
    match r {
        AppendEntriesResponse::Success => b.push(0),
        AppendEntriesResponse::Conflict => b.push(1),
        AppendEntriesResponse::HigherVote(v) => {
            b.push(2);
            vote(&mut b, v)
        }
        AppendEntriesResponse::PartialSuccess(i) => {
            b.push(3);
            opt(&mut b, i)
        }
    }
    b
}
pub(super) fn get_app_resp(
    data: &[u8],
    req: &AppendEntriesRequest<Types>,
) -> io::Result<AppendEntriesResponse<u64>> {
    let mut b = Body(data);
    let r = match b.byte()? {
        0 => AppendEntriesResponse::Success,
        1 => AppendEntriesResponse::Conflict,
        2 => {
            let v = b.vote()?;
            if v.leader_id.term <= req.vote.leader_id.term {
                return Err(bad());
            }
            AppendEntriesResponse::HigherVote(v)
        }
        3 => {
            let i = b.opt()?;
            if i != req.prev_log_id && !req.entries.iter().any(|e| Some(e.log_id) == i) {
                return Err(bad());
            }
            AppendEntriesResponse::PartialSuccess(i)
        }
        _ => return Err(bad()),
    };
    b.done()?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn another_round_or_partial_prefix_cannot_acknowledge_this_append() {
        let d = Domain {
            pool: [1; 16],
            dataset: [2; 16],
            root: [3; 32],
            filesystem: false,
            volume_bytes: 0,
            peer_cache_slots: None,
            peer_disk_slots: None,
            disk_surrender: false,
        };
        let sender = Sender {
            id: 2,
            incarnation: 4,
        };
        let st = Stamp {
            kind: APPEND,
            term: 9,
            round: 33,
        };
        let mut bytes = vec![];
        write(
            &mut bytes,
            &d,
            &peer_root(&d, None),
            sender,
            Stamp {
                kind: APPEND + 1,
                ..st
            },
            &[0],
        )
        .await
        .unwrap();
        let (_, ack) = read(&mut &bytes[..], &d, &peer_root(&d, None), sender, Some(st)).await.unwrap();
        assert_eq!(ack, [0]);
        let different_geometry = Domain {
            filesystem: false,
            volume_bytes: 64 << 20,
            ..d.clone()
        };
        assert!(read(&mut &bytes[..], &different_geometry, &peer_root(&different_geometry, None), sender, Some(st))
            .await
            .is_err());
        for offset in [
            0,
            4,
            6,
            8,
            10,
            12,
            16,
            20,
            36,
            44,
            52,
            60,
            68,
            76,
            84,
            100,
            bytes.len() - 1,
        ] {
            let mut altered = bytes.clone();
            altered[offset] ^= 1;
            assert!(
                read(&mut &altered[..], &d, &peer_root(&d, None), sender, Some(st)).await.is_err(),
                "offset {offset}"
            );
        }
        for len in bytes.len() - END.len()..bytes.len() {
            assert!(read(&mut &bytes[..len], &d, &peer_root(&d, None), sender, Some(st))
                .await
                .is_err());
        }
        let lid = |t, i| Id::new(CommittedLeaderId::new(t, 0), i);
        let req = AppendEntriesRequest::<Types> {
            vote: Vote::new_committed(9, 1),
            prev_log_id: Some(lid(4, 5)),
            entries: vec![E {
                log_id: lid(9, 6),
                payload: EntryPayload::Blank,
            }],
            leader_commit: Some(lid(4, 5)),
        };
        for (term, index, ok) in [(4, 5, true), (9, 6, true), (4, 6, false), (9, 7, false)] {
            let b = app_resp(AppendEntriesResponse::PartialSuccess(Some(lid(
                term, index,
            ))));
            assert_eq!(get_app_resp(&b, &req).is_ok(), ok);
        }
        let mut b = append_req(&d, &req).unwrap();
        assert_eq!(get_append(&d, &b, 9).unwrap().entries, req.entries);
        b.pop();
        assert!(get_append(&d, &b, 9).is_err());
    }
}
