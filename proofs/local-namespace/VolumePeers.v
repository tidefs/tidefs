(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require ScopeProjection.
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require Catalog Leaf RootCatalog SelectedFile PoolTrace NamespacePath Frame VolumeWhole VolumeNeighbors LiveVolumeRead VolumeMapWrite VolumeCut TakeoverReceipt Row.
Import ListNotations.
Definition other target id := if Catalog.id_eq target id then false else true.
Definition keep target row := other target (Catalog.slice row Catalog.Dataset).
Definition body target a b := match Leaf.decode Leaf.format1_payload 1 Catalog.stride a, Leaf.decode Leaf.format1_payload 1 Catalog.stride b with
 |Some xs,Some ys=>if list_eq_dec (list_eq_dec N.eq_dec) (filter (keep target) xs) (filter (keep target) ys) then true else false|_,_=>false end.
Lemma parsed pool prev xs es : Catalog.scan pool prev xs=Some es -> es=map Catalog.parse xs.
Proof. revert prev es;induction xs as [|r xs IH];intros prev es;cbn [Catalog.scan map];[congruence|];destruct (Catalog.admit _ _ _) as [e|] eqn:E;try discriminate;destruct (Catalog.scan _ _ _) as [rest|] eqn:R;try discriminate;intros [= <-];apply Catalog.admit_exact in E as (_&<-&_);cbn;f_equal;now apply (IH _ _ R). Qed.
Lemma lookup_filter target id xs : target<>id -> Catalog.lookup id (filter (fun e=>other target (Catalog.dataset e)) xs)=Catalog.lookup id xs.
Proof. intro Ne. assert (E:forall a b, (if Catalog.id_eq b a then true else false)=true -> a=b) by (intros a b;destruct (Catalog.id_eq b a);congruence).
 apply (ScopeProjection.projected_lookup Catalog.dataset _ E (other target));unfold other;destruct (Catalog.id_eq target id);congruence. Qed.
Lemma parsed_kept target xs : map Catalog.parse (filter (keep target) xs)=filter (fun e=>other target (Catalog.dataset e)) (map Catalog.parse xs).
Proof. induction xs;[reflexivity|];cbn [filter map];change (other target (Catalog.dataset (Catalog.parse a))) with (keep target a);destruct (keep _ _);cbn;congruence. Qed.
Theorem same_envelopes pool target a b es fs : body target a b=true -> Catalog.recover_catalog Leaf.format1_payload pool a=Some es -> Catalog.recover_catalog Leaf.format1_payload pool b=Some fs -> forall id,id<>target -> Catalog.lookup id es=Catalog.lookup id fs.
Proof. unfold body,Catalog.recover_catalog;destruct (Leaf.decode _ _ _ a) as [xs|],(Leaf.decode _ _ _ b) as [ys|];try discriminate;destruct (list_eq_dec _ _ _) as [E|];try discriminate;intros _ X Y id Ne;apply parsed in X,Y;subst es fs;pose proof (f_equal (map Catalog.parse) E) as P;rewrite !parsed_kept in P;rewrite <-(lookup_filter target id (map Catalog.parse xs) ltac:(congruence)),P;apply lookup_filter;congruence. Qed.
Lemma later_ref parent later max k raw r : (parent<=later)%N -> Catalog.ref_decode parent max k raw=Some r -> Catalog.ref_decode later max k raw=Some r.
Proof. rewrite !Catalog.ref_decode_exact;unfold Catalog.valid;intuition lia. Qed.
Lemma same_graph hash disk ctx size rows parent later e ps : (parent<=later)%N -> PoolTrace.entry hash disk ctx size rows parent e=Some ps -> PoolTrace.entry hash disk ctx size rows later e=Some ps.
Proof. intros Bound;unfold PoolTrace.entry;destruct (PoolTrace.classify _) as [t|];try discriminate;destruct (PoolTrace.link t parent e) as [r|] eqn:E;try discriminate;assert (L:PoolTrace.link t later e=Some r).
 { destruct t;cbn [PoolTrace.link] in *;unfold NamespacePath.fs_link,NamespacePath.decode_ref,Catalog.volume_link in *;destruct (_ && _) eqn:C;try discriminate;eapply later_ref;eassumption. } now rewrite L. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context).
Local Abbreviation read := (RootCatalog.read_cat hash disk size ctx).
Local Abbreviation load := (RootCatalog.load hash disk size ctx).
Definition peers target old new := match read old,read new with Some a,Some b=>body target a b|_,_=>false end.
Theorem peer_roots target old new es fs : peers target old new=true -> load old=Some es -> load new=Some fs -> forall id,id<>target -> Catalog.lookup id es=Catalog.lookup id fs.
Proof. unfold peers,RootCatalog.load;destruct (read old),(read new);try discriminate;intros H A B;eapply same_envelopes;eassumption. Qed.
Variables (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N) (id:list N) (cap:N) (src dst:list VolumeMapWrite.entry).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Definition receipt page pos input := peers id (RootCatalog.roots old) roots && VolumeWhole.receipt hash disk size ctx eqe links even p b x y old roots stamp cursor id cap src dst page pos input.
Theorem pool_scope page pos input : VolumeCut.version old<VolumeCut.version tip -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) src -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) dst -> 0<page -> 0<length input -> pos+length input<=N.to_nat cap -> receipt page pos input=true -> exists es fs,
 load (RootCatalog.roots old)=Some es /\ load roots=Some fs /\ (forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs) /\ forall q,q<N.to_nat cap -> LiveVolumeRead.byte (LiveVolumeRead.source hash disk size ctx dst) page q=(if (pos<=?q) && (q<?pos+length input) then Some(nth (q-pos) input 0%N) else LiveVolumeRead.byte (LiveVolumeRead.source hash disk size ctx src) page q).
Proof. intros G S D Pg L B;unfold receipt;rewrite Bool.andb_true_iff;intros [Peers W];destruct (VolumeWhole.whole_volume hash disk size ctx eqe links even p b x y old roots stamp cursor id cap src dst page pos input G S D Pg L B W) as ((es&E&_)&(fs&F&_)&Whole);exists es,fs;repeat split;auto;eapply peer_roots;eassumption. Qed.
End Medium.
