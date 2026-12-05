(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require VolumeRange VolumeMapWrite VolumePublication VolumeNeighbors LiveVolumeRead TakeoverReceipt VolumeCut RootCatalog RootHeader Frame Row FilesystemTrace.
Import ListNotations.
Definition outside_with {T B} (less:T->T->B) (either:B->B->B) lo hi k := either (less k lo) (less hi k).
Definition apart := outside_with N.ltb orb.
Definition projection lo hi := filter (fun e=>apart lo hi (VolumeMapWrite.ordinal e)).
Definition preserved (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}) lo hi a b := if list_eq_dec eqe (projection lo hi a) (projection lo hi b) then true else false.
Lemma outside_lookup k lo hi xs : apart lo hi k=true -> VolumeMapWrite.lookup k (projection lo hi xs)=VolumeMapWrite.lookup k xs.
Proof. intro O;induction xs as [|e xs IH];[reflexivity|]. unfold projection in *;cbn [filter];destruct (apart lo hi (VolumeMapWrite.ordinal e)) eqn:E;cbn [VolumeMapWrite.lookup find] in *;destruct (N.eqb_spec (VolumeMapWrite.ordinal e) k);subst;try congruence;exact IH. Qed.
Lemma map_scope eqe lo hi a b : preserved eqe lo hi a b=true -> forall k,apart lo hi k=true -> VolumeMapWrite.lookup k a=VolumeMapWrite.lookup k b.
Proof. unfold preserved;destruct (list_eq_dec _ _ _) as [E|];try discriminate;intros _ k O;rewrite <-(outside_lookup k lo hi a O),E;apply outside_lookup,O. Qed.
Definition bounds page pos span := (N.of_nat(pos/page),N.of_nat(Nat.pred(pos+span)/page)).
Lemma outside_ordinals page pos n i : 0<page -> 0<n -> let '(lo,hi):=bounds page pos n in apart lo hi (N.of_nat i)=true <-> ~In i (VolumeRange.ordinals page pos n).
Proof. intros P L;destruct n as [|n];[lia|];unfold bounds,VolumeRange.ordinals,VolumeRange.ends_with,apart,outside_with;rewrite Bool.orb_true_iff,!N.ltb_lt,in_seq;assert (pos/page<=Nat.pred(pos+S n)/page) by (apply Nat.Div0.div_le_mono;lia);lia. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context).
Local Abbreviation source := (LiveVolumeRead.source hash disk size ctx).
Lemma prior_at cache page cap i bs j : VolumeRange.disk_prior hash disk (RootCatalog.who ctx) size cache page cap i=Some bs -> j<length bs -> LiveVolumeRead.at_byte (source cache i) j=Some(nth j bs 0%N).
Proof. unfold VolumeRange.disk_prior,LiveVolumeRead.source;destruct (VolumeMapWrite.lookup _ _) as [e|];[destruct (FilesystemTrace.fetch _ _ _ _ _)|];try discriminate;intros [= <-] J;cbn [LiveVolumeRead.at_byte];[apply nth_error_nth',J|now rewrite nth_repeat]. Qed.
Lemma target_at id cache i bs j : VolumePublication.map_at hash disk size ctx id cache i=Some bs -> j<length bs -> LiveVolumeRead.at_byte (source cache i) j=Some(nth j bs 0%N).
Proof. unfold VolumePublication.map_at,LiveVolumeRead.source;destruct (VolumeMapWrite.lookup _ _) as [e|];try discriminate;intros ->;apply nth_error_nth'. Qed.
Variables (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (cap:N) (src dst:list VolumeMapWrite.entry).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
(* The projection is checked on immutable maps before publication. Authentication
   in the final image binds those same maps to the two retained label records. *)
Definition receipt page pos input := let '(lo,hi):=bounds page pos (length input) in preserved eqe lo hi src dst && VolumeNeighbors.confirm hash disk size ctx eqe links even p b x y old roots stamp cursor id cap src dst page pos input.
Theorem whole_volume page pos input : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) src -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) dst -> 0<page -> 0<length input -> pos+length input<=N.to_nat cap -> receipt page pos input=true ->
 VolumeNeighbors.selected hash disk size ctx id old src /\ VolumeNeighbors.selected hash disk size ctx id tip dst /\ forall q,q<N.to_nat cap ->
 LiveVolumeRead.byte (source dst) page q=(if (pos<=?q) && (q<?pos+length input) then Some(nth (q-pos) input 0%N) else LiveVolumeRead.byte (source src) page q).
Proof. intros G S D Pg L B;unfold receipt,bounds;rewrite Bool.andb_true_iff;intros [Scope Good];destruct (VolumeNeighbors.retained_neighbors hash disk size ctx eqe links even p b x y old roots stamp cursor id cap src dst page pos input G S D Pg B Good) as (_&A&Z&T);split;[exact A|];split;[exact Z|];intros q Q.
 pose proof (Nat.div_mod q page ltac:(lia)) as Div;pose proof (Nat.mod_upper_bound q page ltac:(lia)) as Mod.
 destruct (in_dec Nat.eq_dec (q/page) (VolumeRange.ordinals page pos (length input))) as [I|I].
 - destruct (T _ I) as (a&z&V&W&Len&Same&Byte);assert (J:q mod page<length a) by (rewrite Len;unfold VolumeRange.width,EditLayout.width_at,EditLayout.width_with;nia).
   unfold LiveVolumeRead.byte;rewrite (target_at id dst (q/page) z (q mod page) W ltac:(lia)),(prior_at _ _ _ _ _ _ V J),(Byte _ J);replace (q/page*page+q mod page) with q by nia;destruct (_ && _);reflexivity.
 - assert (O:apart (N.of_nat(pos/page)) (N.of_nat(Nat.pred(pos+length input)/page)) (N.of_nat(q/page))=true) by (exact (proj2 (outside_ordinals _ _ _ _ Pg L) I)).
   pose proof (map_scope _ _ _ _ _ Scope _ O) as E;assert (Out:((pos<=?q) && (q<?pos+length input))=false).
   { apply Bool.not_true_is_false;intro C;apply Bool.andb_true_iff in C as [F H];apply Nat.leb_le in F;apply Nat.ltb_lt in H;apply I,VolumeRange.indices;nia. }
   unfold LiveVolumeRead.byte,LiveVolumeRead.source;now rewrite Out,E. Qed.
End Medium.
