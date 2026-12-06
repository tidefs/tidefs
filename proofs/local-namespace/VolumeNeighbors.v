(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require VolumeRange VolumeMapWrite VolumePublication VolumeReceipt TakeoverReceipt VolumeCut RootCatalog RootHeader SelectedFile Frame Frontier Row GenesisScan.
Import ListNotations.
Section Compare.
Variables (before after:nat->option(list N)) (page cap pos:nat) (input:list N).
Definition same i := match VolumeRange.prepare before page cap pos input i,after i with Some (_,want),Some got=>Frame.equal got want|_,_=>false end.
Definition compare := forallb same (VolumeRange.ordinals page pos (length input)).
Lemma covers : compare=true <-> forall i,In i (VolumeRange.ordinals page pos (length input)) -> exists old, before i=Some old /\ length old=VolumeRange.width page cap i /\ after i=Some (VolumeRange.piece page cap pos input old i).
Proof. unfold compare;rewrite forallb_forall;split;intros H i I;specialize (H i I);unfold same,VolumeRange.prepare in *.
 - destruct (before i) as [old|];try discriminate;destruct (_=?_) eqn:L;try discriminate;destruct (after i);try discriminate;apply Frame.equal_true in H;apply Nat.eqb_eq in L;exists old;congruence || intuition congruence.
 - destruct H as (old&->&L&->);rewrite L,Nat.eqb_refl;apply Frame.equal_true;reflexivity. Qed.
Theorem bytes i : 0<page -> pos+length input<=cap -> compare=true -> In i (VolumeRange.ordinals page pos (length input)) -> exists old new,
 before i=Some old /\ after i=Some new /\ length old=VolumeRange.width page cap i /\ length new=length old /\ forall j,j<length old -> nth j new 0%N=(if (pos<=?i*page+j) && (i*page+j<?pos+length input) then nth (i*page+j-pos) input 0%N else nth j old 0%N).
Proof. intros Pg B C I;destruct (proj1 covers C _ I) as (old&O&L&E);destruct (VolumeRange.piece_exact 0%N _ _ _ _ _ _ Pg B I L) as [Len Byte];exists old,(VolumeRange.piece page cap pos input old i);repeat split;auto. Qed.
Lemma missing_source i : In i (VolumeRange.ordinals page pos (length input)) -> before i=None -> compare=false.
Proof. intros I F;destruct compare eqn:E;auto;pose proof (proj1 covers E _ I) as (?&H&_);congruence. Qed.
End Compare.
Section Final.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context) (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}).
Variables (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (cap:N) (src dst:list VolumeMapWrite.entry).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation prior page := (VolumeRange.disk_prior hash disk (RootCatalog.who ctx) size src page (N.to_nat cap)).
Local Abbreviation observed := (VolumePublication.map_at hash disk size ctx id dst).
Definition confirm page pos input := VolumeReceipt.finish hash disk size ctx eqe links even p b x y old roots stamp cursor id cap dst [] &&
 VolumePublication.preview eqe hash disk size cursor ctx (RootCatalog.roots old) id cap src [] && compare (prior page) observed page (N.to_nat cap) pos input.
Definition selected r cache := exists es,RootCatalog.load hash disk size ctx (RootCatalog.roots r)=Some es /\ VolumePublication.mapped hash disk size ctx es (SelectedFile.revision r) id=Some cache.
(* The proposed RootSet is not yet a published label. Check both measured
   maps and derive every changed frame from the source and caller's input;
   a self-consistent staging plan is not evidence that the request was met. *)
Definition preview page pos input := VolumePublication.preview eqe hash disk size cursor ctx (RootCatalog.roots old) id cap src [] && VolumePublication.preview eqe hash disk size cursor ctx roots id cap dst [] && compare (prior page) observed page (N.to_nat cap) pos input.
Theorem preview_neighbors page pos input : Forall (fun e=>Row.fits (VolumeMapWrite.row e)) src -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) dst -> 0<page -> pos+length input<=N.to_nat cap -> preview page pos input=true -> selected old src /\ selected tip dst /\ forall i,In i (VolumeRange.ordinals page pos (length input)) -> exists a z,
 prior page i=Some a /\ observed i=Some z /\ length a=VolumeRange.width page (N.to_nat cap) i /\ length z=length a /\ forall j,j<length a -> nth j z 0%N=(if (pos<=?i*page+j) && (i*page+j<?pos+length input) then nth (i*page+j-pos) input 0%N else nth j a 0%N).
Proof. intros S D Pg B;unfold preview;rewrite !Bool.andb_true_iff;intros [[A V] C];destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ S A) as (es&E&M&_);destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ D V) as (fs&F&N&_);split;[exists es;auto|];split;[exists fs;auto|];intros i I;eapply bytes;eassumption. Qed.
Theorem wrong_piece_refused page pos input i oldbytes got : In i (VolumeRange.ordinals page pos (length input)) -> prior page i=Some oldbytes -> observed i=Some got -> got<>VolumeRange.piece page (N.to_nat cap) pos input oldbytes i -> preview page pos input=false.
Proof. intros I A Z W;destruct (preview _ _ _) eqn:P;auto;unfold preview in P;apply Bool.andb_true_iff in P as [_ C];destruct (proj1 (covers _ _ _ _ _ _) C i I) as (c&H&_&E);congruence. Qed.
Theorem retained_neighbors page pos input : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) src -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) dst -> 0<page -> pos+length input<=N.to_nat cap -> confirm page pos input=true ->
 TakeoverReceipt.gather links (VolumeCut.version tip) even p b x y=GenesisScan.Retained [old;tip] /\ selected old src /\ selected tip dst /\ forall i,In i (VolumeRange.ordinals page pos (length input)) -> exists a z,
 prior page i=Some a /\ observed i=Some z /\ length a=VolumeRange.width page (N.to_nat cap) i /\ length z=length a /\ forall j,j<length a -> nth j z 0%N=(if (pos<=?i*page+j) && (i*page+j<?pos+length input) then nth (i*page+j-pos) input 0%N else nth j a 0%N).
Proof. intros G S D Pg B;unfold confirm;rewrite !Bool.andb_true_iff;intros [[R A] C];apply (VolumeReceipt.final_root _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in R as (Scan&_&_&_&V);destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ S A) as (es&E&M&_);destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ D V) as (fs&F&N&_);split;[exact Scan|];split;[exists es;auto|];split;[exists fs;auto|];intros i I;eapply bytes;eassumption. Qed.
End Final.
