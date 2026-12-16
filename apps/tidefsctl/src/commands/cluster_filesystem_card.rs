// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::filesystem_guest::serve_with_recall;
use super::filesystem_mount::{with_writer, ClusterFilesystem, WriterStart};
use crate::commands::quorum_holder::{replay_return, return_grant};
use rustix::net::{send, sockopt, AddressFamily, SendFlags, SocketType};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tidefs_card_peer::link::{Link, Retirement};
use tidefs_card_peer::{Filesystem, Grant};
use tidefs_delegation_rpc::{GrantOffer, Scope};
use tidefs_posix_filesystem_adapter_daemon::{serve_quorum_guest, QuorumMountReport};

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(flatten)]
    cluster: ClusterFilesystem,
    /// Replay only the recorded drain; use the supervisor's private receipt pipe.
    #[arg(long, hide = true)]
    recover_return: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection<E> {
    pub pool: [u8; 16],
    pub dataset: [u8; 16],
    pub minimum_generation: u64,
    card: [u8; 6],
    owner: [u8; 6],
    attachment: u64,
    session: u64,
    recovery: bool,
    pub export: E,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Export {
    QuorumFilesystem {
        authority: [u8; 32],
        uid: u32,
        gid: u32,
    },
}

impl<E> Selection<E> {
    pub(super) fn grant(&self, generation: u64, key: [u8; 32]) -> io::Result<Grant> {
        Grant::new(self.card, self.owner, self.attachment, self.session, generation, key)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub(super) fn recalled(_: tidefs_delegation_rpc::GateError) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "card writer recalled")
}

pub(super) fn unused_refusal(error: io::Error, returned: io::Result<u64>) -> io::Error {
    match returned {
        Ok(_) => error,
        Err(handback) => io::Error::new(
            error.kind(),
            format!("{error}; unused grant return unconfirmed: {handback}"),
        ),
    }
}

pub(super) fn receive_card<E: serde::de::DeserializeOwned>(
    wire: BorrowedFd<'_>, control: BorrowedFd<'_>,
) -> io::Result<(UnixStream, Selection<E>, [u8; 32])> {
    if rustix::process::geteuid().as_raw() == 0 {
        return Err(invalid("card owner must be unprivileged"));
    }
    match (sockopt::socket_domain(&wire)?, sockopt::socket_type(&wire)?) {
        (AddressFamily::PACKET, SocketType::RAW) => (),
        (AddressFamily::UNIX, SocketType::SEQPACKET)
            if rustix::net::getpeername(&wire)?.is_some() => (),
        _ => return Err(invalid("quorum card owner needs an inherited frame socket")),
    }
    if sockopt::socket_domain(&control)? != AddressFamily::UNIX
        || sockopt::socket_type(&control)? != SocketType::STREAM
    {
        return Err(invalid("quorum card owner needs a private manager stream"));
    }
    let mut manager = UnixStream::from(control.as_fd().try_clone_to_owned()?);
    manager.peer_addr()?;
    manager.set_read_timeout(Some(Duration::from_secs(10)))?;
    manager.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut size = [0; 4];
    manager.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    if !(1..=65536).contains(&len) {
        return Err(invalid("invalid card selection length"));
    }
    let mut selection = vec![0; len];
    manager.read_exact(&mut selection)?;
    let selection: Selection<E> = serde_json::from_slice(&selection)
        .map_err(|_| invalid("invalid quorum card selection"))?;
    if selection.recovery {
        return Err(invalid("quorum card does not accept local root recovery"));
    }
    let mut key = [0; 32];
    manager.read_exact(&mut key)?;
    selection.grant(selection.minimum_generation, key)?;
    Ok((manager, selection, key))
}

pub(super) fn card_ready(offer: GrantOffer) -> [u8; 69] {
    let mut ready = [0; 69];
    ready[..8].copy_from_slice(&offer.view.applied_index.get().to_le_bytes());
    // The manager persists this identity before exposing the first grant byte.
    ready[37..53].copy_from_slice(&offer.scope.holder);
    ready[53..61].copy_from_slice(&offer.scope.incarnation.get().to_le_bytes());
    ready[61..69].copy_from_slice(&offer.serial.get().to_le_bytes());
    ready
}

pub(super) struct CardReturn {
    pub scope: Scope,
    pub authority: [u8; 32],
    pub grant: NonZeroU64,
    opened: NonZeroU64,
}

impl CardReturn {
    pub fn receive() -> io::Result<Self> {
        if rustix::process::geteuid().as_raw() == 0 {
            return Err(invalid("card owner must be unprivileged"));
        }
        let mut request = [0; 104];
        let mut source = io::stdin().lock();
        source.read_exact(&mut request)?;
        if source.read(&mut [0])? != 0 {
            return Err(invalid("oversized card return request"));
        }
        let number = |at| NonZeroU64::new(u64::from_le_bytes(request[at..at + 8].try_into().unwrap()))
            .ok_or_else(|| invalid("invalid card return request"));
        Ok(Self {
            scope: Scope {
                pool: request[..16].try_into().unwrap(),
                dataset: request[16..32].try_into().unwrap(),
                holder: request[64..80].try_into().unwrap(),
                incarnation: number(80)?,
            },
            authority: request[32..64].try_into().unwrap(),
            grant: number(88)?,
            opened: number(96)?,
        })
    }

    pub fn confirm(self, closed: NonZeroU64) -> io::Result<()> {
        if closed <= self.opened {
            return Err(invalid("non-advancing quorum return"));
        }
        let mut receipt = io::stdout().lock();
        receipt.write_all(&closed.get().to_le_bytes())?;
        receipt.flush()
    }
}

pub(super) fn run(args: Args) -> io::Result<()> {
    if args.recover_return {
        let request = CardReturn::receive()?;
        let (client, permit) = args.cluster.recover_card_return(request.scope, request.authority, request.grant)?;
        let (_, closed) = tokio::runtime::Builder::new_current_thread().enable_all().build()?
            .block_on(replay_return(&client, permit))?;
        return request.confirm(closed);
    }
    let (wire, control) = (io::stdin(), io::stdout());
    let (manager, s, key) = receive_card(wire.as_fd(), control.as_fd())?;
    let Export::QuorumFilesystem { authority, uid, gid } = s.export;
    if args.cluster.identity() != (s.pool, s.dataset, authority) {
        return Err(invalid("quorum card authority does not match the selected dataset"));
    }
    let link = Link { ethernet: wire.as_fd(), manager: manager.as_fd() };
    with_writer(args.cluster, WriterStart::Direct, None, |client, holder, rt, slot, offer| {
        if (offer.scope.pool, offer.scope.dataset) != (s.pool, s.dataset) {
            return Err(invalid("wrong quorum grant"));
        }
        let opened = offer.view.applied_index.get();
        if opened < s.minimum_generation {
            return Err(unused_refusal(
                invalid("regressed quorum grant"),
                rt.block_on(return_grant(client, holder, offer, slot)),
            ));
        }
        let grant = s.grant(opened, key)?;
        let mut file = Filesystem::remountable(grant);
        let mut queue = match client.attach_filesystem_queue(holder, offer, slot) {
            Ok(queue) => queue,
            Err(error) => return Err(unused_refusal(
                error,
                rt.block_on(return_grant(client, holder, offer, slot)),
            )),
        };
        let mut report = QuorumMountReport::default();
        let mut counts = [0u64; 5];
        let mut exposed = false;
        let served = serve_with_recall(client, holder, slot, offer, |stop| {
            serve_quorum_guest(&mut queue, rt, &mut report, (uid, gid), |dispatch| {
                let ready = card_ready(offer);
                holder.publish_attachment(offer, || {
                    // A partial or interrupted send is not evidence that the
                    // launcher could not install this grant. Fail closed.
                    exposed = true;
                    if send(&manager, &ready, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)?
                        != ready.len()
                    {
                        return Err(io::Error::other("short card admission report"));
                    }
                    Ok(())
                }).map_err(recalled)??;
                link.serve_quorum_file_until(stop.as_fd(), |bytes| {
                    if let Some(reply) = file.exchange(bytes, |packet, priority, capacity| {
                        let reply = dispatch(packet, priority, capacity)?;
                        if priority {
                            counts[4] += 1;
                        } else if reply[4..8] == [0; 4] {
                            let opcode = u32::from_le_bytes(packet[4..8].try_into().unwrap());
                            if let Some(n) = [16, 20, 30, 50].iter().position(|&n| n == opcode) {
                                counts[n] += 1;
                            }
                        }
                        Ok(reply)
                    })? {
                        holder.publish_attachment(offer, || link.send_now(reply.bytes))
                            .map_err(recalled)??;
                    }
                    Ok(())
                })
            })
        });
        let retirement = match served {
            Ok(retirement) => retirement,
            Err(error) if !exposed => {
                return Err(unused_refusal(error, rt.block_on(queue.finish_quiesced(return_grant))));
            }
            Err(error) => return Err(error),
        };
        let drained = match retirement {
            Retirement::Clean => file.ready_for_handback(),
            Retirement::GuestLost => file.quiesced(),
        };
        if !drained {
            return Err(io::Error::other("incomplete filesystem handback"));
        }
        // The FUSE dispatcher and volatile handles are already dropped.
        // Neither kind of retirement can return an unresolved edit.
        let closed = rt.block_on(queue.finish_quiesced(return_grant))?;
        if closed <= opened {
            return Err(io::Error::other("non-advancing quorum return"));
        }
        (&manager).write_all(&closed.to_le_bytes())?;
        for count in counts {
            (&manager).write_all(&count.to_le_bytes())?;
        }
        Ok(())
    })
}
