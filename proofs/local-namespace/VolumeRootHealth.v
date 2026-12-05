(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require PoolTrace VolumePeers VolumeAdmission VolumeMapWrite VolumeCut TakeoverReceipt FilesystemTrace RootCatalog RootHeader RootReferences Leaf Frame Frontier Row.
Import ListNotations.
Definition tag := 3.
Definition stride := 16.
Definition empty := Leaf.encode tag stride [].
Lemma profile : Leaf.profile tag stride Leaf.format1_payload.
Proof. unfold Leaf.profile;repeat split;apply Nat.ltb_lt || apply Nat.leb_le;vm_compute;reflexivity. Qed.
Lemma decode_empty payload : Leaf.decode Leaf.format1_payload tag stride payload=Some [] <-> payload=empty.
Proof. rewrite Leaf.leaf_exact by apply profile;unfold empty;split;[tauto|intros ->;split;[reflexivity|split;[constructor|apply Nat.le_0_l]]]. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (c:RootHeader.context) (size:N).
Local Abbreviation life := (PoolTrace.life hash disk c size).
Local Abbreviation alloc := (Frontier.read_root hash disk c size).
Local Abbreviation load := (RootCatalog.load hash disk size c).
Definition payload rs := FilesystemTrace.fetch hash disk (RootCatalog.who c) size (PoolTrace.direct c rs RootCatalog.Life).
Theorem recovery_lifecycle rs : life rs=true <-> payload rs=Some empty.
Proof. unfold PoolTrace.life;fold (payload rs);destruct (payload rs) as [b|];[|intuition discriminate].
 split.
 - destruct (Leaf.decode Leaf.format1_payload 3 16 b) as [[|r rs']|] eqn:E;try discriminate;intros _;f_equal;apply decode_empty,E.
 - intros [= ->];assert (OK:Leaf.decode Leaf.format1_payload 3 16 empty=Some []) by (apply decode_empty;reflexivity);now rewrite OK. Qed.
Theorem physical_lifecycle rs : RootHeader.sized c -> RootReferences.typed3 rs -> Frame.layout size -> life rs=true -> let r:=RootReferences.lifecycle rs in exists im,disk (RootReferences.addr r)=Some im /\ im=Frame.image (RootCatalog.key c RootCatalog.Life (RootReferences.revision r)) empty /\ hash im=RootCatalog.nums (RootReferences.digest r).
Proof. intros C T L H;apply recovery_lifecycle in H;unfold payload,FilesystemTrace.fetch,PoolTrace.direct in H;cbn [FilesystemTrace.allocation FilesystemTrace.address FilesystemTrace.expected] in H;apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L (RootCatalog.binding_typed _ _ _ C T)) in H as (_&_&_&_&_&im&R&_&_&I&D);exists im;auto. Qed.
Definition guarded {A} rs (prepare:unit->option A) := if life rs then prepare tt else None.
Theorem failed_life_no_stage {A} rs (prepare:unit->option A) : payload rs<>Some empty -> guarded rs prepare=None.
Proof. intro F;unfold guarded;destruct (life rs) eqn:E;auto;apply recovery_lifecycle in E;contradiction. Qed.
Variable equal:forall a b:RootReferences.row,{a=b}+{a<>b}.
Definition retained old new cursor := if equal (RootReferences.lifecycle old) (RootReferences.lifecycle new) then life new &&
 match alloc old,alloc new with Some lo,Some hi=>(lo<=?hi)%N && (hi=?cursor)%N|_,_=>false end else false.
Theorem both_roots old new cursor : retained old new cursor=true <-> RootReferences.lifecycle old=RootReferences.lifecycle new /\ payload old=Some empty /\ payload new=Some empty /\ exists prior,alloc old=Some prior /\ (prior<=cursor)%N /\ alloc new=Some cursor.
Proof. unfold retained;destruct (equal _ _) as [Same|Ne];[|intuition congruence].
 assert (E:payload old=payload new) by (unfold payload,PoolTrace.direct,RootCatalog.bind;cbn [RootCatalog.get];now rewrite Same).
 rewrite andb_true_iff,recovery_lifecycle,E;destruct (alloc old) as [lo|],(alloc new) as [hi|];try (split;[intuition discriminate|intros (_&_&_&q&A&_&B);congruence]).
 rewrite andb_true_iff,N.leb_le,N.eqb_eq;split;[intros [P [L ->]];repeat split;auto;exists lo;auto|intros (_&_&P&q&[= <-]&L&[= ->]);auto]. Qed.
Variables (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (cap:N) (src dst:list VolumeMapWrite.entry).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Definition receipt page pos input := retained (RootCatalog.roots old) roots cursor && VolumePeers.receipt hash disk size c eqe links even p b x y old roots stamp cursor id cap src dst page pos input.
Definition direct_ready rs n := (exists entries,load rs=Some entries) /\ alloc rs=Some n /\ life rs=true.
Theorem retained_direct page pos input : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) src -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) dst -> 0<page -> 0<length input -> pos+length input<=N.to_nat cap -> receipt page pos input=true -> exists prior,direct_ready (RootCatalog.roots old) prior /\ direct_ready roots cursor /\ (prior<=cursor)%N.
Proof. intros G S D Pg L B;unfold receipt;rewrite andb_true_iff;intros [H W];apply both_roots in H as (_&A&Z&n&O&LE&N);apply recovery_lifecycle in A,Z;destruct (VolumePeers.pool_scope hash disk size c eqe links even p b x y old roots stamp cursor id cap src dst page pos input G S D Pg L B W) as (es&fs&E&F&_);exists n;unfold direct_ready;intuition eauto. Qed.
End Medium.
