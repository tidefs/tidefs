(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Manifest ManifestAppend PoolTrace Catalog Frame Row Leaf NamespacePath.
Import ListNotations.
Record item := Item { role:PoolTrace.dataset_role; id:list N; capacity:N; manifest:Manifest.placement }.
Definition row x := Manifest.location (manifest x).
Definition off x := Row.offset (row x).
Definition envelope x := Catalog.E (PoolTrace.code (role x)) (id x) (capacity x) (Catalog.ref_encode (row x)).
Definition key t id r := match t with PoolTrace.Filesystem=>NamespacePath.key id NamespacePath.Manifest (Row.revision r)
 | PoolTrace.Volume=>Frame.map_key (Catalog.Q id Catalog.VolumeMap r) end.
Definition decode m g e := match PoolTrace.classify (Catalog.tag e) with None=>None | Some t=>
 match PoolTrace.link t g e with None=>None | Some r=>Some (Item t (Catalog.dataset e) (Catalog.capacity e) (Manifest.At m (key t (Catalog.dataset e) r) r)) end end.
Definition shape x := match role x with PoolTrace.Filesystem=>capacity x=0%N | PoolTrace.Volume=>Catalog.good_capacity (capacity x)=true end.
Lemma link_inverse g x : Manifest.usable g (row x) -> shape x -> PoolTrace.link (role x) g (envelope x)=Some (row x).
Proof. destruct x as [[] id cap p];cbn [shape role capacity envelope row];intros U C.
 - subst cap;apply Manifest.edge_inverse,U.
 - destruct U as [F [O V]];apply Catalog.writer_link;assumption. Qed.
Lemma typed_inverse m g x : Manifest.usable g (row x) -> shape x -> Manifest.device (manifest x)=m -> Manifest.identity (manifest x)=key (role x) (id x) (row x) -> decode m g (envelope x)=Some x.
Proof. intros U C M K;unfold decode. assert (R:PoolTrace.classify (Catalog.tag (envelope x))=Some (role x)) by (destruct x as [[]];reflexivity).
 rewrite R,link_inverse by assumption;destruct x as [t i c [dev k r]];cbn [envelope Catalog.dataset Catalog.capacity id capacity role row manifest Manifest.device Manifest.location Manifest.identity] in *;now subst. Qed.
Definition addr_ok size next seen x := Frame.slot size (off x) && (off x<?next)%N && negb (existsb (N.eqb (off x)) seen).
Lemma addr_exact size next seen x : addr_ok size next seen x=true <-> Frame.slot size (off x)=true /\ (off x<next)%N /\ ~In (off x) seen.
Proof. unfold addr_ok;rewrite !andb_true_iff,N.ltb_lt,negb_true_iff,<-not_true_iff_false,existsb_exists.
 split;[intros [[S N] H];repeat split;auto;intro I;apply H;exists (off x);auto using N.eqb_refl|intros [S [N H]];split;auto;intros (v&I&E);apply N.eqb_eq in E;congruence]. Qed.
Section Write.
Variable equal:forall x y:item,{x=y}+{x<>y}.
Definition gate m g size next prev seen x := let b:=Catalog.encode (envelope x) in
 match Catalog.admit (Frame.pool_id m) prev b with Some e=>match decode m g e with Some y=>if equal x y then addr_ok size next seen x else false|_=>false end|_=>false end.
Fixpoint check m g size next prev seen xs := match xs with []=>true | x::rest=>gate m g size next prev seen x && check m g size next (Some (id x)) (off x::seen) rest end.
Definition records xs := map envelope xs.
Definition eligible pool prev x := Catalog.eligible pool prev (id x)=true.
Lemma gate_exact m g size next prev seen x : Catalog.fits (envelope x) ->
 gate m g size next prev seen x=true <-> eligible (Frame.pool_id m) prev x /\ decode m g (envelope x)=Some x /\ addr_ok size next seen x=true.
Proof. intro F;unfold gate,Catalog.admit;rewrite Catalog.parse_encode,Catalog.encode_size by exact F. rewrite Nat.eqb_refl;cbn [andb].
 change (Catalog.dataset (envelope x)) with (id x);unfold eligible;destruct (Catalog.eligible _ _ _), (decode _ _ _) as [y|];try (split;intros;intuition congruence).
 destruct (equal x y);intuition congruence. Qed.
Lemma checked_records m g size next prev seen xs : Forall (fun x=>Catalog.fits (envelope x)) xs -> check m g size next prev seen xs=true ->
 Catalog.ordered_records (Frame.pool_id m) prev (records xs) /\ PoolTrace.collect (decode m g) (records xs)=Some xs.
Proof. intros F;revert prev seen;induction F;intros prev seen;cbn [check records map PoolTrace.collect];intros G;[split;constructor|].
 apply andb_true_iff in G as [G T];apply gate_exact in G as [E [D _]];[|assumption]. destruct (IHF _ _ T) as [O R];split;[constructor;assumption|unfold records in R;now rewrite D,R]. Qed.
Lemma checked_offsets m g size next prev seen xs : Forall (fun x=>Catalog.fits (envelope x)) xs -> check m g size next prev seen xs=true ->
 NoDup seen -> NoDup (rev (map off xs)++seen) /\ Forall (fun x=>Frame.slot size (off x)=true /\ (off x<next)%N) xs.
Proof. intro F;revert prev seen;induction F;intros prev seen G N;[split;[exact N|constructor]|]. apply andb_true_iff in G as [G T];apply gate_exact in G as [_ [_ A]];[|assumption]. apply addr_exact in A as (S&L&I).
 destruct (IHF _ _ T (NoDup_cons _ I N)) as [U V];cbn [map rev];rewrite <-app_assoc;split;[exact U|constructor;auto]. Qed.
Definition pack m g size next xs := if check m g size next None [] xs && (length xs <=? Leaf.limit Leaf.format1_payload Catalog.stride) then Some (Leaf.encode 1 Catalog.stride (map Catalog.encode (records xs))) else None.
Theorem catalog_reads_inputs m g size next xs b : Forall (fun x=>Catalog.fits (envelope x)) xs -> pack m g size next xs=Some b ->
 Catalog.recover_catalog Leaf.format1_payload (Frame.pool_id m) b=Some (records xs) /\ PoolTrace.collect (decode m g) (records xs)=Some xs /\
 NoDup (map off xs) /\ Forall (fun x=>Frame.slot size (off x)=true /\ (off x<next)%N) xs.
Proof. intros F;unfold pack;destruct (_ && _) eqn:G;try discriminate;intros [= <-];apply andb_true_iff in G as [C B];apply Nat.leb_le in B.
 destruct (checked_records _ _ _ _ _ _ _ F C) as [O R];destruct (checked_offsets _ _ _ _ _ _ _ F C (NoDup_nil _)) as [N V];rewrite app_nil_r in N.
 split;[apply Catalog.catalog_writer_reader;[unfold Leaf.profile;repeat split;apply Nat.ltb_lt || apply Nat.leb_le;reflexivity|exact O|unfold records;now rewrite length_map]|].
 split;auto;split;auto;rewrite <-rev_involutive with (l:=map off xs);now apply NoDup_rev. Qed.
Theorem selected_intended m g size next xs b x : Forall (fun x=>Catalog.fits (envelope x)) xs -> pack m g size next xs=Some b -> In x xs ->
 match Catalog.recover_catalog Leaf.format1_payload (Frame.pool_id m) b with Some es=>match Catalog.lookup (id x) es with Some e=>decode m g e|None=>None end|None=>None end=Some x.
Proof. intros F P I;destruct (catalog_reads_inputs _ _ _ _ _ _ F P) as [R [D _]];rewrite R. pose proof (in_map envelope _ _ I) as E.
 pose proof (Catalog.catalog_selection _ _ _ _ _ R E) as Sel;change (Catalog.lookup (id x) (records xs)=Some (envelope x)) in Sel;rewrite Sel. apply PoolTrace.collect_exact in D. unfold records in D.
 clear -D I. induction xs as [|a xs IH];[contradiction|]. inversion D;subst;destruct I as [<-|I];auto. Qed.
(* Valid input is admitted, not merely safe if admitted. In particular the
   writer accepts retained older manifests as well as newly staged ones. *)
Definition proper m g size next x := Manifest.usable g (row x) /\ shape x /\ Manifest.device (manifest x)=m /\
 Manifest.identity (manifest x)=key (role x) (id x) (row x) /\ Frame.slot size (off x)=true /\ (off x<next)%N.
Lemma check_valid m g size next prev seen xs : Catalog.ordered_records (Frame.pool_id m) prev (records xs) ->
 Forall (proper m g size next) xs -> NoDup (rev (map off xs)++seen) -> check m g size next prev seen xs=true.
Proof. revert prev seen;induction xs as [|x xs IH];intros prev seen O P U;[reflexivity|]. inversion P as [|? ? (Use&Sh&M&K&Slot&Before) Ps];subst.
 inversion O as [|? ? ? F E Os];subst. cbn [map rev] in U;rewrite <-app_assoc in U;cbn [app] in U.
 assert (Fresh:~In (off x) seen) by (assert (H:NoDup (off x::seen)) by (eapply NoDup_app_remove_l;exact U);now inversion H).
 cbn [check];apply andb_true_iff;split;[apply (gate_exact _ _ _ _ _ _ _ F);repeat split;[exact E|now apply typed_inverse|apply addr_exact;auto]|now apply IH]. Qed.
Theorem pack_valid m g size next xs : Catalog.ordered_records (Frame.pool_id m) None (records xs) -> Forall (proper m g size next) xs ->
 NoDup (map off xs) -> length xs<=Leaf.limit Leaf.format1_payload Catalog.stride ->
 pack m g size next xs=Some (Leaf.encode 1 Catalog.stride (map Catalog.encode (records xs))).
Proof. intros O P U B;unfold pack;rewrite check_valid by (rewrite ?app_nil_r;auto using NoDup_rev);now apply Nat.leb_le in B;rewrite B. Qed.
End Write.
