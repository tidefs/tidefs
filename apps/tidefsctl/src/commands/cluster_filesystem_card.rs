// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::filesystem_guest::serve_with_recall;
use super::filesystem_mount::{with_writer, ClusterFilesystem};
use crate::commands::quorum_holder::return_grant;
use rustix::net::{send, sockopt, AddressFamily, SendFlags, SocketType};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tidefs_card_peer::{link::Link, Filesystem, Grant};
use tidefs_posix_filesystem_adapter_daemon::{serve_quorum_guest, QuorumMountReport};

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(flatten)]
    cluster: ClusterFilesystem,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    pool: [u8; 16],
    dataset: [u8; 16],
    minimum_generation: u64,
    card: [u8; 6],
    owner: [u8; 6],
    attachment: u64,
    session: u64,
    recovery: bool,
    export: Export,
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

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn recalled(_: tidefs_delegation_rpc::GateError) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "card writer recalled")
}

fn unused_refusal(error: io::Error, returned: io::Result<u64>) -> io::Error {
    match returned {
        Ok(_) => error,
        Err(handback) => io::Error::new(
            error.kind(),
            format!("{error}; unused grant return unconfirmed: {handback}"),
        ),
    }
}

pub(super) fn run(args: Args) -> io::Result<()> {
    let (wire, control) = (io::stdin(), io::stdout());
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
    let s: Selection = serde_json::from_slice(&selection)
        .map_err(|_| invalid("invalid quorum card selection"))?;
    let mut key = [0; 32];
    manager.read_exact(&mut key)?;
    let Export::QuorumFilesystem { authority, uid, gid } = s.export;
    if s.recovery || args.cluster.identity() != (s.pool, s.dataset, authority) {
        return Err(invalid("quorum card authority does not match the selected dataset"));
    }
    Grant::new(s.card, s.owner, s.attachment, s.session, s.minimum_generation, key)?;
    let link = Link { ethernet: wire.as_fd(), manager: manager.as_fd() };
    with_writer(args.cluster, None, |client, holder, rt, slot, offer| {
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
        let grant = Grant::new(s.card, s.owner, s.attachment, s.session, opened, key)?;
        let mut file = Filesystem::new(grant);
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
                let mut ready = [0; 37];
                ready[..8].copy_from_slice(&opened.to_le_bytes());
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
                link.serve_until(Some(stop.as_fd()), |bytes| {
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
        if let Err(error) = served {
            if !exposed {
                return Err(unused_refusal(
                    error,
                    rt.block_on(queue.finish_unmounted(return_grant)),
                ));
            }
            return Err(error);
        }
        if !file.finished() {
            return Err(io::Error::other("incomplete filesystem handback"));
        }
        // D came from the platform, not the card. Only the exact committed
        // quorum return releases the manager's durable card history.
        let closed = rt.block_on(queue.finish_unmounted(return_grant))?;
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
