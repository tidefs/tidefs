# Operate a clustered Linux block volume

This guide covers the canonical volume opened through `tidefsctl` and
Linux ublk. It does not cover clustered FUSE or local block exports.

## Provision and start

Follow [initial voter provisioning](../validation/clustered-ublk-cut/README.md#prepare-the-initial-voter-media)
to issue host-owned credentials, verify an exported seed, and generate
the public deployment bundle. Use your own keys, addresses, and dedicated
blank member disks. You do not need the test runner or its credentials.
If seed installation is interrupted or the command reports that it could not
print the completed report, repeat
`cluster volume-install-seed` with `--resume`, using the same offline
source, trusted report, and dedicated target before enrollment. The command
syncs and verifies the entire payload. If both label regions match the
source, it returns the report without writing. If the primary is blank and
the backup is blank or matches, it writes only the missing labels. If the
command refuses, do not enroll or clear that target. Use blank media instead.

If `volume-create-deployment` reports that it published the bundle but
could not print its path, keep the bundle at the path in the error. Before
opening devices, run `cluster volume-voter --check` on each voter to check the
bundle against that voter's local keys. Do not delete the directory to retry:
the generator refuses to replace it. A parent directory sync failure is
different; the directory may exist without confirmed durable publication.

Keep the original seed and its verification report, the complete public
deployment bundle, and each voter's recorded journal ID. Keep the actual
journals and private keys separate from the member disks they protect.
Keep each holder's persistent state and key on its own host. If you plan
to [hold acquisitions for maintenance](../validation/clustered-ublk-cut/README.md#hold-block-acquisition-for-planned-maintenance),
enroll a separate operator credential when you generate the deployment.

Run the [static voter preflight](../validation/clustered-ublk-cut/README.md#prepare-the-initial-voter-media)
to review expiry dates for the configured CA, original voter endpoints,
holders, and optional operator. It uses the local clock, marks expired
entries, and still rejects expired credentials for the selected slot. It
does not check live endpoints, journals, or quorum.

Once voters have opened their members, check
[committed reservations](../validation/clustered-ublk-cut/README.md#check-committed-reservations)
before investigating a blocked attachment. Use the operator key if you
enrolled one; you do not need a writer's private key on the operator host.
Without an operator credential, run the check on an enrolled writer's host.

Follow the [writer attachment](../validation/clustered-ublk-cut/README.md#attach-the-initial-writer)
or [reader attachment](../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
procedure for the device. Read-only attachment requires a working RDMA
route; it does not fall back to TCP for cold payloads.

The clustered writer exposes a 4 KiB write-through block device. A write
reports success only after the voters confirm the commit. Linux discard
(`BLKDISCARD`, including `blkdiscard` without `--zeroout`) is not supported.
A zeroout (`BLKZEROOUT`) writes zeros to the requested aligned blocks; it
neither reclaims space nor securely erases the underlying media. If an
operation does not confirm, do not infer that no write committed.

## Recover without changing authority

Use the evidence you still have to choose the recovery procedure.

| Situation | What to do |
| --- | --- |
| Voter restarted and its member, journal, and keys survived | Reopen the same slot with the same media, journal, and keys. Do not start a new journal or pass `--create` if the journal already contains Raft state. |
| Stopped original or promoted voter lost only its member disk | Follow [offline member rebuild](../validation/clustered-ublk-cut/README.md#rebuild-a-stopped-voters-member-disk). Use the verified seed, that slot's surviving journal and recorded ID, and the original certificates and keys. Expiry alone does not block offline replay. To start the rebuilt voter, renew any expired endpoint certificates, then verify fresh quorum status. |
| Status is `unknown` or attachment reports `grant unconfirmed` | Restore voter connectivity and check the deployment identities. An unknown result is neither an empty grant list nor evidence that a request did not commit. Do not reset holder state or attempt to replace the grant. |
| An existing holder still owns a grant | [Request exact recall](../validation/clustered-ublk-cut/README.md#request-recall-of-a-live-block-grant) or use [orderly writer handoff](../validation/clustered-ublk-cut/README.md#request-an-orderly-writer-handoff). Close users of the old device and wait for the committed return. A recall receipt alone does not confirm drain or return. |
| A writer stopped after receiving a ticket but before attaching | [Cancel the exact pending writer ticket](#cancel-an-abandoned-writer-ticket) with that writer's credential. Return any existing grants separately. |
| A managed Linux writer stopped before device admission or lost its kernel | Recover only the exact grant on the original node: use `--unused-ublk` before admission, or [reboot recovery](#recover-a-managed-linux-writer-after-its-original-node-reboots) after admission. |
| The holder drained but could not confirm return | [Recover the exact return](../validation/clustered-ublk-cut/README.md#recover-a-drained-block-grant-return) on the original holder with its key, state, and grant serial. This requires the valid saved checkpoint. |
| The slot's journal was lost along with its member, or the journal no longer matches | Do not use member rebuild to replace the journal. Keep the remaining copies and check whether a live quorum is still available. |
| No quorum can be restored, or a holder cannot prove drain | Preserve the remaining journals, member disks, and holder state. Do not reinitialize them, infer a return from process exit, or treat a disappeared device as a fence. The CLI has no force-release or lost-quorum recovery operation for this volume. |

A confirmed status describes a committed position. Even an empty grant
list does not authorize an attachment; the attachment still needs its own
grant. A maintenance hold blocks new acquisition. It does not drain an
existing holder or prove that a machine or RDMA endpoint is fenced.

An expired holder or operator certificate stays in the sealed roster. It does not
prevent voters from reopening an existing journal or another, valid holder
from authenticating. Expiry does not release a grant, lift a maintenance hold,
or fence a machine. Return grants before their holder certificates expire when possible. A recovery reissue does
not replace the sealed enrollment.
Do not remove an expired row or replace its certificate in the deployment:
either edit changes the roster seal.

### Cancel an abandoned writer ticket

A stopped writer can leave a ticket in the quorum even if no device ever
attached and `volume-status` reports no grants. Confirm that the waiting
process has stopped. If its `queued writer ticket` message is lost, query
with that writer’s enrolled credential:

```sh
tidefsctl cluster volume-status --deployment /secure/deployment.toml \
  --holder "$HOLDER_ID" --private-key /secure/writer.key --json
```

A confirmed view reports `own_pending_writer_ticket` as the exact number
or `null` if that writer has no pending ticket. Other writers cannot see
it, and `--operator` omits the field. An `unknown` result does not tell you
whether a ticket still exists. Exit `0` means the confirmed report was
written. Exit `2` means quorum could not confirm the view. If stdout
cannot accept the report, the command exits `1`; rerun it with working
stdout rather than interpreting missing output as an empty grant set.
Use CLI and voter binaries from the same
build: older voter replies lack the ticket field. A ticket is not a grant
serial or a fence.
Use its exact number to cancel:

```sh
tidefsctl cluster volume-cancel-writer-ticket \
  --deployment /secure/deployment.toml --holder "$HOLDER_ID" \
  --private-key /secure/writer.key --ticket "$TICKET"
```

Exit `0` confirms cancellation or its retained receipt. Exit `2` means
unconfirmed: restore quorum and retry the same ticket with the same
credential. Exit `3` means there is no matching pending ticket or retained
cancellation receipt for that writer. The grant may already have issued;
check fresh reservation status. Exit `1` reports a local error. If the
error says cancellation was confirmed but stdout rejected the receipt,
restore stdout and rerun with the same ticket and enrolled identity. The
output failure does not undo the cancellation.

Cancellation does not undo recalls, return any grant, reset a holder's
activation marker, or fence a host. Do not retry the old attachment; use a
new enrolled holder after all existing grants have drained and returned.
If the original writer leaf expired, issue a current holder leaf from the
original writer request with the original CA. Keep the sealed deployment and
its original leaf unchanged:

```sh
tidefsctl cluster volume-credentials issue /secure/writer-reissue \
  --ca /secure/offline-ca --request /secure/writer.request.der \
  --role holder --days 90
```

Pass `--holder-certificate /secure/writer-reissue/leaf.der` to both commands
with the original writer key. This reissue does not permit attachment,
acquisition, or retirement. A different key or CA cannot recover the ticket.

### Recover an expired operator certificate

If you still control the enrolled operator key and the original CA, issue a
new operator leaf from the original public request. Keep the CA key offline
and leave the deployment and original leaf unchanged:

```sh
tidefsctl cluster volume-credentials issue /secure/operator-reissue \
  --ca /secure/offline-ca --request /secure/operator.request.der \
  --role operator --days 90
```

Copy only the new public `leaf.der` to the operator host. Pass it with the
original private key:

```sh
tidefsctl cluster volume-maintenance --deployment /secure/deployment.toml \
  --private-key /secure/operator.key \
  --operator-certificate /secure/operator-reissue.der status
```

If a fresh quorum confirms the expected hold, use the same credentials
with `resume --hold HOLD`, replacing `HOLD` with that exact hold ID. The
option is also available on `volume-status --operator` and the operator
subcommands of `volume-learner` (after the subcommand name). All voters that
may serve operator requests must run a build that accepts the reissue.

This renews the certificate, not the key. It requires the same public key,
subject, issuer, and a current client certificate signed directly by the
original CA. It does not invalidate an older certificate that is still
current. Do not reissue for a lost or compromised key. There is no operator
key rotation, voter renewal, or CA replacement procedure here.

### Check a frame-source certificate before startup

Issue the enrolled source leaf with `volume-credentials issue --role
frame-source` and the DNS name or IP used by the reader. A source must
authenticate as a holder and serve TLS to readers. `volume-voter --check`
and voter startup reject a configured source leaf that lacks TLS server
authentication. A sink can still use a client-only holder leaf.

`block attach-reader` checks that the `source_name` in the reader route
matches the enrolled source certificate before contacting voters or
creating a device. If this check fails, correct the reader route to match
the enrolled certificate and retry with the same holder state. The live
TLS handshake still verifies the peer.

The `frame-source-return` profile is for recovery only. If the optional
source route is invalid, you can reopen the voter without
`--frame-source-config`. This does not release a source grant.

### Recover a managed Linux writer after its original node reboots

If `block attach-writer` admitted a device and then lost its kernel before
saving a return, reboot the **same holder node** using its original private
state, enrollment, and key. After a voter majority is available, run:

```sh
tidefsctl cluster volume-recover-return --deployment /secure/deployment.toml \
  --holder "$HOLDER_ID" --private-key /secure/holder.key \
  --state-dir /secure/holder-state --grant "$GRANT_SERIAL" --rebooted-ublk
```

Use the exact grant serial reported by a fresh `volume-status`. Recovery
checks the authenticated admission record and the old Linux boot UUID,
recalls only that grant, and saves and confirms its return. It does not
open a block device. If the receipt is lost, retry the same command.
After a committed return, a different holder can attach. Writes committed
before recall remain in the volume; the command does not recover data that
was only buffered in the stopped kernel or an application.

Do not use this option on a replacement node, with copied or restored
holder state, or if the old kernel can resume. A process kill in the same
boot, missing or old-format admission evidence, and a minority do not
release the grant. This option is only for the managed Linux ublk writer,
not guest, card, or native attachments, readers, or external consumers.
If the original writer leaf has expired, issue a client-only holder leaf
from the original request and CA as described below. Add
`--holder-certificate /secure/holder-reissue/leaf.der` to the same command.
The voters may recall the exact stopped writer grant on the sealed roster;
the managed command still requires the original authenticated local record.
The same recovery leaf works with `--unused-ublk` if the writer never admitted
a device. Neither flag allows a replacement node or a new attachment.

### Recover a saved holder return after certificate expiry

If `volume-recover-return` refuses an expired writer, block reader, or
frame-source certificate, keep the sealed deployment, original key, and original state
directory. A lost host, missing device, or expired leaf is not proof of
drain. You need the authenticated checkpoint saved after the device and
its accepted I/O drained. A reader must also drain its cache and in-flight
receives. A frame source must stop accepting demands and settle its
outstanding sends before it can save a checkpoint.

Issue a current client-only holder leaf from the original public request
and offline CA. Copy only `leaf.der` to the holder. Do not edit the roster.

```sh
tidefsctl cluster volume-credentials issue /secure/holder-reissue \
  --ca /secure/offline-ca --request /secure/holder.request.der \
  --role holder --days 90

tidefsctl cluster volume-recover-return --deployment /secure/deployment.toml \
  --holder "$HOLDER_ID" --private-key /secure/holder.key \
  --holder-certificate /secure/holder-reissue/leaf.der \
  --state-dir /secure/holder-state --grant "$GRANT_SERIAL"
```

For a colocated frame source, issue the replacement with
`--role frame-source-return --name "$SOURCE_NAME"` instead of `--role holder`.
Use the original source request and the same DNS name or IP used to issue
the enrolled source leaf. Do not use the dual-purpose `frame-source`
profile. Pass the original source holder ID, key, and the `state_dir`
from its frame-source configuration to `volume-recover-return`. This does
not require starting the voter or its source worker.

A successful reply names the committed return, not just an accepted request.
If the command reports a committed index but cannot write the receipt to
stdout, it exits with status 1. Restore stdout and rerun the same command
with the saved checkpoint to retrieve the receipt. An output failure does
not undo the return.
If the previous recall round is stale, a fresh quorum may refresh the
already-closing grant before the command retries. If confirmation fails, keep
the checkpoint and restore quorum; do not bypass the reservation. Recovering a
reader return leaves the frame source's grant alone. The source must confirm
its own return before a writer can acquire the volume. A recovered source
return likewise leaves a still-attached reader's reservation alone.

The reissue cannot attach a writer or reader, serve frames, replace a key,
or start an ordinary recall. Only the exact expired managed writer recovery
above can initiate recall before a checkpoint exists. Use a distinct
enrolled holder for the next attachment. Do not reissue for a lost or
compromised key.

### Recover after a voter credential expires

If an original voter reports an expired consensus or holder-service
certificate, keep its row and keys. That slot cannot start with the expired
local credential. The other two original voters can reopen and confirm
grants if their own credentials and connectivity are intact. An expired
credential does not remove a voter or reduce the majority requirement.
Block voters check both consensus certificates against their local clock
on each exchange, including on an existing TLS connection. A Raft request
already submitted before expiry can still commit; an unconfirmed result
does not prove it was rolled back.
Holders validate each service route independently. If one route fails TLS
authentication, the holder can try another pinned voter without sending
the RPC to the failed route. This does not turn a malformed reply into a
retry or an unconfirmed result into a decision.
When a running block voter's holder-service certificate expires according
to its local clock, it stops both listeners so the other voters can elect a
leader that holders can reach. This neither removes the stopped voter from
membership nor returns any grant. If a local frame source cannot confirm
its return through the surviving quorum, treat that grant as unresolved.
If only one voter is available, restore a majority; do not reinitialize or
replace a pin in the manifest. An original block voter can separately renew
its [consensus credential](#renew-an-original-block-consensus-certificate)
and its [holder-service credential](#renew-an-original-block-holder-service-certificate).

### Renew an original block consensus certificate

Update all original voters and any block learner or promoted voter to a
build that supports consensus reissue before switching a leaf. Older peers
reject a changed leaf even when it uses the original key. Keep the original
public DER in the deployment and keep the original private key on its voter.

1. On the offline issuer, issue from the original CA using the original
   consensus CSR and exact name in the voter's consensus row:

   ```sh
   tidefsctl cluster volume-credentials issue /offline/slot1-consensus-next \
     --ca /offline/volume-ca --request /offline/slot1-consensus.request.der \
     --role consensus --name voter1-raft.example.internal --days 30
   ```

2. Copy only the issued `leaf.der` to the voter. Add
   `--consensus-certificate /etc/tidefs/slot1-consensus-next.der` to its
   usual `cluster volume-voter` command. Run `volume-voter --check` first
   with the original deployment, slot, both local keys and new leaf. Omit
   the journal and devices for this check. It shows the original and supplied
   consensus expiry dates, but does not check quorum.
3. While the other two voters can confirm quorum, stop this voter normally
   and restart it with that option and the same journal and devices. Check
   confirmed `volume-status` and normal I/O before stopping another voter.
   After an expiry outage, reopen at least two original voters (or restore a
   majority of the current membership if already replaced). One renewed
   voter cannot confirm a grant or reopen a writer by itself.

This does not reload live credentials, replace keys or rotate a CA. It does
not change learner or promoted credential pins. Use the separate promoted
procedure below for slot 4. The option cannot be used with `--create` or
`--rebuild-member`. An expired holder-service leaf
still needs separate renewal. If a key has been lost or compromised, do
not reissue it; follow membership replacement with a surviving quorum.

### Renew an original block holder-service certificate

Update voters, holders and frame-source hosts to a TideFS build that supports
service reissue before switching a leaf. Older clients accept only the
original DER. Retain the original deployment and its certificate files;
clients use the original service row to check key, issuer, subject and server
name. Do not copy the new leaf over the original roster leaf.

1. On the offline issuer, issue from the original CA using the original
   service CSR and exact original service name:

   ```sh
   tidefsctl cluster volume-credentials issue /offline/slot1-service-next \
     --ca /offline/volume-ca --request /offline/slot1-service.request.der \
     --role service --name voter1-service.example.internal --days 30
   ```

2. Copy only the output `leaf.der` to the voter. Add
   `--holder-service-certificate /etc/tidefs/slot1-service-next.der` to its
   usual `cluster volume-voter` command. Use the same `--holder-service-key`,
   original deployment, local slot, journal directory and devices. Run
   `volume-voter --check` first with the deployment, slot, both local keys and
   new leaf (omit the journal and devices). It shows the original and supplied
   service expiry dates and tests local credentials; it does not check quorum.
3. While the other two voters can confirm quorum, stop this voter normally
   and restart it with that option. Confirm live `volume-status` and normal
   I/O before taking another voter down. After an expiry outage, the same
   option can reopen the original journal if the consensus credential is
   still current. Recovering a second live voter is still required for quorum.

This is a restart, not a live reload. It preserves the same private key;
use membership replacement, not reissue, for a compromised key. It is not
supported for new enrollment or CA replacement. Renew consensus separately.
For a promoted service, use the procedure below.

### Renew the promoted block consensus certificate

Keep the original slot 4 consensus DER from the replacement. Its digest is
part of the existing journal seal and membership. This is a same-key restart,
not another replacement. Use a build that supports this procedure on all
surviving voters.

1. On the offline issuer, issue from the original CA using slot 4's original
   consensus CSR and exact server name:

   ```sh
   tidefsctl cluster volume-credentials issue /offline/promoted-consensus-next \
     --ca /offline/volume-ca --request /offline/promoted-consensus.request.der \
     --role consensus --name promoted-peer.example.internal --days 30
   ```

2. Confirm final replacement and let both surviving originals apply it. On
   each original voter, add `--promoted-consensus-original
   /etc/tidefs/promoted-consensus-original.der` to its usual `cluster
   volume-voter` command. The argument is the **original** public slot 4
   consensus leaf, not the renewal or the service leaf. Restart one original
   voter at a time; each checks the exact digest in its local final journal
   before serving. Without this file an original voter can still use the
   exact slot 4 certificate while it is current, not the reissue.
3. Stop slot 4. In its usual `cluster volume-learner --deployment … serve`
   command, keep the same `--certificate`, `--private-key`, consensus address
   and name, journal, devices and service arguments. Add
   `--consensus-certificate-reissue /etc/tidefs/promoted-consensus-next.der`
   and restart. Confirm `volume-status` through a successor majority before
   relying on the renewed voter. It still cannot confirm anything alone.

After expiry, at least one original with the committed final configuration
and original DER is needed to form a quorum with renewed slot 4. If neither
original applied final, restore a quorum and finish applying it before
switching slot 4. These arguments cannot be used for new enrollment or
member rebuild. `volume-voter --check` does not inspect the final journal
and does not accept `--promoted-consensus-original`. This does not reload
live credentials, renew the separate holder service, or rotate keys or CAs.

### Renew the promoted block holder-service certificate

After replacement commits, keep the exact saved replacement operands,
including the original service address, name and DER, and keep the promoted
voter's original keys and journal. Update holders, operators and frame-source
hosts to a build that supports promoted service renewal. Save and distribute
the published `.successor` route while an original service is reachable.
That file continues to carry the original leaf, even after it expires.

1. On the offline issuer, issue from the original CA using the promoted
   service's original CSR and exact server name:

   ```sh
   tidefsctl cluster volume-credentials issue /offline/promoted-service-next \
     --ca /offline/volume-ca --request /offline/promoted-service.request.der \
     --role service --name promoted-service.example.internal --days 30
   ```

2. Stop slot 4. With the same consensus credential, journal, devices, service
   address, name and private key, restart its usual `cluster volume-learner
   --deployment … serve` command. Keep `--service-certificate` pointing to
   the original DER and add `--service-certificate-reissue
   /etc/tidefs/promoted-service-next.der`. Do not replace the original file.
3. Confirm `volume-status` through a successor majority before relying on
   the reopened service. A lone promoted voter still cannot confirm status,
   resume a hold, or grant a writer.

Reissue requires the final replacement in the local journal. It cannot be
used during learner enrollment, joint membership, or offline member rebuild.
It does not renew the promoted consensus leaf, replace keys or rotate a CA.
If the key is lost or compromised, do not reissue it. The current carrier
supports only one membership replacement.

### Reopen a voter with an expired optional frame route

On restart, `volume-voter --frame-source-config` can reopen the voter
without starting the colocated source if only the source or its configured
sink certificate expired. The voter still needs current consensus and
holder-service certificates. The log names the expired route credential.
Static `--check` and new enrollment (`--create`) still refuse the expired
pair. Other invalid route inputs are errors.

This does not change the roster, allow cold payload fallback, or return a
previous source grant. If a source grant is still reserved, check quorum
status and use its original drain evidence. The absence of a frame listener
is not proof of drain.

### Reopen a voter with an occupied optional frame port

If the optional frame port is already in use, `volume-voter` reopens
without the frame source. Check the `optional frame source disabled`
diagnostic and confirm quorum with `volume-status`. To restore the frame
source, free the configured port, then restart the voter. The voter does not
retry the bind while running. An occupied consensus or holder-service port
still prevents startup, and `--create` still requires the configured frame
port to bind. No grant is returned by skipping the frame listener.

### Reopen a voter without its frame-source state directory

If the optional source's `state_dir` is missing, `volume-voter` reopens
without the source. It does not create a replacement directory or return
the source's grant. An invalid path, such as a symlink in place of the
directory, still prevents startup. Static `--check` and `--create` still
require the directory.

Use `volume-status` to check the reservation with a live quorum. If the
source still holds a grant, preserve its original state and recover only
from an authenticated drain checkpoint. Do not initialize a fresh state
directory to replace the lost source or treat this restart as a return.

## Replace one original voter

Follow the [planned replacement procedure](../validation/clustered-ublk-cut/README.md#replace-one-original-block-voter)
while the original quorum is available. If a replacement reply is lost,
use maintenance status to identify the committed phase. Keep the same hold
and exact saved request once the intent exists. Restore both majorities if
the configuration is joint. Resume only after fresh successor quorum
status confirms the expected intent and hold. This procedure does not
recover a lost quorum or authorize reclaiming a holder's device.

Before losing access to the original holder-service endpoints, use
`volume-learner save-route` and distribute the resulting `.successor` file
with the protected deployment files. It lets clients reach and authenticate
the promoted slot directly; it does not replace a live majority or make a
follower answer as leader. If no original service is reachable and no
trusted route was saved, restore access to an original service. Do not
substitute the proposed address or certificate into the sealed roster.

If the save command loses its output, rerun it while an authenticated original
service is still reachable. It confirms an existing file only if it matches
the published route byte for byte and both the file and directory sync.
It does not replace a conflicting file or follow a symlink.

When restarting an admitted candidate, use its recorded consensus address,
name, certificate, and key. After the replacement intent commits, keep the
recorded holder-service address, name, certificate, and key too. The
candidate refuses to serve if its restart configuration disagrees with
these records. An offline member-only rebuild does not start either listener.

A retry after candidate credential expiry is not a new identity check. The
operator and responding voter must still authenticate. Only the exact intent
already recorded in the voter's journal may bypass a new candidate probe;
its completed receipt is historical. Unfinished changes still require the
applicable live majorities, and an unrecorded intent still needs both live
candidate endpoints. Keep the saved public certificates with the request.
