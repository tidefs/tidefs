(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Lia.
Require Manifest NamespacePath Frame Row Leaf Catalog.
Import ListNotations.
Definition role r := match r with Manifest.Root=>NamespacePath.Manifest | Manifest.Directory=>NamespacePath.Directory | Manifest.Table=>NamespacePath.Inodes end.
Lemma same_key id r v : Manifest.key id r v=NamespacePath.key id (role r) v.
Proof. destruct r;reflexivity. Qed.
Lemma shared_decoder g bytes : option_map (fun p=>(Manifest.dir p,Manifest.table p)) (Manifest.decode g bytes)=NamespacePath.split_manifest g bytes.
Proof. unfold Manifest.decode,NamespacePath.split_manifest,NamespacePath.table_parts.
 change (Leaf.decode Leaf.format1_payload (NamespacePath.tag NamespacePath.Manifest) (NamespacePath.stride NamespacePath.Manifest) bytes) with (Leaf.decode Frame.maximum (Manifest.tag Manifest.Root) Manifest.stride bytes).
 destruct (Leaf.decode _ _ _ _) as [[|row [|? ?]]|];try reflexivity.
 change NamespacePath.decode_ref with Manifest.edge. change NamespacePath.ref_width with Manifest.width.
 destruct (Manifest.edge g (firstn Manifest.width row)),(Manifest.edge g (skipn Manifest.width row));reflexivity. Qed.
(* FramePlacement supplies one ordinal in its typed key, not another ordinal in
   the serialized reference. Fixed-width Rust fields supply fits. *)
Definition native p := Row.fits (Manifest.location p) /\ Row.ordinal (Manifest.location p)=Frame.ordinal (Manifest.identity p).
Definition off p := Row.offset (Manifest.location p).
Definition earlier size next p := Frame.slot size (off p) && (off p<?next)%N.
Definition pack m id g size next d t := if earlier size next d && earlier size next t then Manifest.pack m id g d t else None.
Definition accepts m id g size next d t := Manifest.belongs m id g Manifest.Directory d /\ Manifest.belongs m id g Manifest.Table t /\
 off d<>off t /\ Frame.slot size (off d)=true /\ (off d<next)%N /\ Frame.slot size (off t)=true /\ (off t<next)%N.
Definition body d t := Manifest.encode (Manifest.Pair (Manifest.location d) (Manifest.location t)).
Lemma usable_checks m id g r p : native p -> Manifest.checks m id g r p=true <-> Manifest.belongs m id g r p.
Proof. intros [Fit Ord];rewrite Manifest.checks_exact;unfold Manifest.belongs,Manifest.usable;split;[intros [M [K V]];rewrite K in Ord;change (Row.ordinal (Manifest.location p)=0%N) in Ord;tauto|tauto]. Qed.
Theorem pack_exact m id g size next d t bytes : native d -> native t ->
 (pack m id g size next d t=Some bytes <-> accepts m id g size next d t /\ bytes=body d t).
Proof. intros D T;unfold pack,earlier,Manifest.pack,accepts,body.
 destruct (_ && _) eqn:P;[|split;[discriminate|intros ((B&J&O&S&L&Q&A)&_);exfalso;apply N.ltb_lt in L,A;rewrite S,Q,L,A in P;discriminate]].
 repeat rewrite andb_true_iff in P;repeat rewrite N.ltb_lt in P.
 destruct (_ && _) eqn:G;[intros;repeat rewrite andb_true_iff in G;rewrite negb_true_iff,N.eqb_neq in G;rewrite (usable_checks _ _ _ _ _ D),(usable_checks _ _ _ _ _ T) in G;intuition congruence|].
 split;[discriminate|intros ((B&J&O&_)&_);apply (usable_checks _ _ _ _ _ D) in B;apply (usable_checks _ _ _ _ _ T) in J;apply N.eqb_neq in O;unfold off in O;rewrite B,J,O in G;discriminate]. Qed.
Theorem pack_reads_inputs m id g size next d t bytes : native d -> native t -> pack m id g size next d t=Some bytes ->
 NamespacePath.split_manifest g bytes=Some (Manifest.location d,Manifest.location t) /\
 Manifest.device d=m /\ Manifest.device t=m /\ Manifest.identity d=NamespacePath.key id NamespacePath.Directory (Row.revision (Manifest.location d)) /\
 Manifest.identity t=NamespacePath.key id NamespacePath.Inodes (Row.revision (Manifest.location t)).
Proof. intros D T W;apply (pack_exact _ _ _ _ _ _ _ _ D T) in W as [((Md&Kd&Ud)&(Mt&Kt&Ut)&_) ->];rewrite <-shared_decoder.
 unfold body;rewrite Manifest.manifest_inverse by assumption;repeat split;assumption. Qed.

(* One fresh manifest frame cannot change either earlier child's bytes. No
   digest injectivity, block writes spanning slots, or flush semantics assumed. *)
Definition append (disk:Frame.disk) next image : Frame.disk := fun a=>if (a=?next)%N then Some image else disk a.
Definition newrow g next hash id bytes := Row.R 0 next 1 g (N.of_nat (length bytes)) 2 (hash (Frame.image (NamespacePath.key id NamespacePath.Manifest g) bytes)).
Lemma leaf_before hash disk member size id r p next image : (Row.offset p<next)%N ->
 NamespacePath.leaf_rows hash (append disk next image) member size id r p=NamespacePath.leaf_rows hash disk member size id r p.
Proof. intro L;unfold NamespacePath.leaf_rows,NamespacePath.fetch,Frame.read_frame,append.
 assert (N:(Row.offset p=?next)%N=false) by (apply N.eqb_neq;lia);now rewrite N. Qed.
Theorem appended_tables hash disk m id g size next d t bytes : native d -> native t -> Frame.layout size -> Frame.slot size next=true ->
 length id=16 -> (g<Row.bound 8)%N -> pack m id g size next d t=Some bytes ->
 let after:=append disk next (Frame.image (NamespacePath.key id NamespacePath.Manifest g) bytes) in
 NamespacePath.tables hash after m size id (newrow g next hash id bytes)=Some (Manifest.location d,Manifest.location t).
Proof. intros D T L S Id G W. pose proof (pack_reads_inputs _ _ _ _ _ _ _ _ D T W) as [Decode _].
 unfold NamespacePath.tables;cbv zeta;assert (Read:NamespacePath.fetch hash (append disk next (Frame.image (NamespacePath.key id NamespacePath.Manifest g) bytes)) m size id NamespacePath.Manifest (newrow g next hash id bytes)=Some bytes).
 { unfold NamespacePath.fetch;apply Frame.member_read_exact;[exact L|apply (Manifest.well_typed id Manifest.Root);assumption|].
   apply (Frame.slot_exact _ _ L) in S as [A [B C]].
   unfold NamespacePath.request,newrow;cbn [Row.allocation Row.revision Row.payload_len Row.offset Row.digest Frame.identity Frame.declared Frame.digest];split;[reflexivity|];split;[reflexivity|];split;[exact A|];split;[exact B|];split;[exact C|].
   eexists;split;[unfold append;now rewrite N.eqb_refl|];rewrite Nat2N.id;repeat split;auto.
   apply NamespacePath.split_manifest_exact in Decode as (row&->&Len&_). unfold Leaf.encode;rewrite length_app,Leaf.header_length;cbn [concat];rewrite app_nil_r,Len;vm_compute;lia. }
 rewrite Read;exact Decode. Qed.
Theorem appended_lookup hash disk m id g size next d t bytes name : native d -> native t -> Frame.layout size -> Frame.slot size next=true ->
 length id=16 -> (g<Row.bound 8)%N -> pack m id g size next d t=Some bytes ->
 let after:=append disk next (Frame.image (NamespacePath.key id NamespacePath.Manifest g) bytes) in
 NamespacePath.resolve hash after m size id (newrow g next hash id bytes) name=
 match NamespacePath.leaf_rows hash disk m size id NamespacePath.Directory (Manifest.location d),
 NamespacePath.leaf_rows hash disk m size id NamespacePath.Inodes (Manifest.location t) with Some dr,Some ir=>NamespacePath.lookup id (Row.revision (Manifest.location t)) name dr ir |_,_=>None end.
Proof. intros D T L S Id G W;cbv zeta;unfold NamespacePath.resolve;rewrite (appended_tables _ _ _ _ _ _ _ _ _ _ D T L S Id G W).
 apply (pack_exact _ _ _ _ _ _ _ _ D T) in W as [(_&_&_&_&A&_&B) _];rewrite !leaf_before by assumption;reflexivity. Qed.
