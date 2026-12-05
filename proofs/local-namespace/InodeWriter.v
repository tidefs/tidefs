(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Names Inodes Row Leaf Catalog Frame FileKey FileRevision FileMapWire NamespacePath CrashFileView FilesystemTrace LinkedRows PoolTrace.
Import ListNotations.
(* Some key fields are NOT in an inode row: the containing member, dataset,
   inode object and root ordinal are supplied by the reader. Compare the
   reconstructed placement with the producer's one before publishing it. *)
Record item := Item { birth:N; member:Frame.member; shape:Frame.kind; place:FilesystemTrace.placement }.
Definition key x := Frame.identity (FilesystemTrace.expected (place x)).
Definition row x := let p:=place x in let ref:=FilesystemTrace.expected p in let k:=key x in
 Row.R (Frame.ordinal k) (FilesystemTrace.address p) (FilesystemTrace.allocation p) (Frame.version k)
 (N.of_nat (Frame.declared ref)) (Frame.code (Frame.ty k)) (Frame.digest ref).
Definition wire x := LinkedRows.write_inode (birth x,Catalog.ref_encode (row x)).
Definition recover m id parent bytes := let e:=NamespacePath.edge id parent bytes in
 match CrashFileView.root_ref e with Some (k,r)=>Some (Item (CrashFileView.inode e) m k (FilesystemTrace.root e k r)) | None=>None end.
Definition same_kind (k l:Frame.kind) := match k,l with Frame.Data,Frame.Data|Frame.Metadata,Frame.Metadata=>true |_,_=>false end.
Lemma same_kind_exact k l : same_kind k l=true <-> k=l.
Proof. destruct k,l;cbn;intuition congruence. Qed.
Inductive field := SameBirth | SameMember | SameShape | SamePlace.
Definition checks := [SameBirth;SameMember;SameShape;SamePlace].
Section Equal.
Variable eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}.
Definition agrees x y f := match f with SameBirth=>(birth x=?birth y)%N | SameMember=>Frame.same_member (member x) (member y)
 | SameShape=>same_kind (shape x) (shape y) | SamePlace=>if eqp (place x) (place y) then true else false end.
Lemma equal_exact x y : forallb (agrees x y) checks=true <-> x=y.
Proof. destruct x as [b m k p],y as [d u t q];cbn [checks forallb agrees birth member shape place];
 rewrite !andb_true_iff,N.eqb_eq,Frame.same_member_exact,same_kind_exact;destruct (eqp p q);intuition congruence. Qed.
Definition emit m id parent x := let bytes:=wire x in match recover m id parent bytes with Some y=>if forallb (agrees x y) checks then Some bytes else None | None=>None end.
Theorem emit_exact m id parent x b : emit m id parent x=Some b <-> b=wire x /\ recover m id parent b=Some x.
Proof. unfold emit;destruct (recover _ _ _ _) as [y|] eqn:R.
 - destruct (forallb _ _) eqn:E;split;try discriminate;intros H.
   + injection H as <-;apply equal_exact in E;now subst.
   + now destruct H as [-> _].
   + destruct H as [-> H];rewrite R in H;injection H as <-;rewrite (proj2 (equal_exact _ _) eq_refl) in E;discriminate.
 - split;[discriminate|intros [-> H];congruence]. Qed.

Definition valid m id parent x := member x=m /\ Frame.ty (key x)=shape x /\ Frame.object (key x)=FileKey.file_object (birth x) /\
 Frame.owner (key x)=id /\ Frame.ordinal (key x)=0%N /\ FilesystemTrace.allocation (place x)=1%N /\
 ((0<birth x) /\ birth x<=Frame.version (key x)<=parent)%N /\ (Frame.declared (FilesystemTrace.expected (place x))<=FileMapWire.max)%nat.
Lemma root_tag k r : Row.fits r -> Row.kind r=Frame.code k -> CrashFileView.root_kind (Catalog.ref_encode r)=Some k.
Proof. intros F K;unfold CrashFileView.root_kind,Catalog.ref_encode;rewrite Row.slices_inverse.
 - unfold Row.parts,Row.scalar;rewrite K;destruct k;reflexivity.
 - pose proof Row.fields_unique as U;now inversion U.
 - apply Row.parts_shaped,F.
 - cbn;tauto. Qed.
Lemma typed_ref parent n k r : Row.fits r -> Row.ordinal r=0%N -> Catalog.valid parent (N.of_nat FileMapWire.max) (Frame.code k) r ->
 (n<=Row.revision r)%N -> forall id,CrashFileView.root_ref (CrashFileView.E id n parent (Catalog.ref_encode r))=Some (k,r).
Proof. intros F O V B id;destruct V as [A [W [L K]]];unfold CrashFileView.root_ref;cbn [CrashFileView.ref_bytes CrashFileView.table CrashFileView.inode];rewrite root_tag with (k:=k) by assumption.
 assert (D:Catalog.ref_decode parent (N.of_nat FileMapWire.max) (Frame.code k) (Catalog.ref_encode r)=Some r).
 { apply Catalog.ref_decode_exact;split;[apply Row.pack_length,Row.parts_shaped,F|];split;[apply Catalog.ref_roundtrip|unfold Catalog.valid];auto. }
 rewrite D,(proj2 (FileRevision.window_exact (N.to_nat n) (N.to_nat (Row.revision r)) (N.to_nat parent)) ltac:(lia));reflexivity. Qed.
Lemma produced_edge id parent x : (birth x<Row.bound 8)%N -> NamespacePath.edge id parent (wire x)=CrashFileView.E id (birth x) parent (Catalog.ref_encode (row x)).
Proof. intro Fit;unfold NamespacePath.edge,wire;rewrite LinkedRows.written_id by exact Fit. unfold LinkedRows.write_inode;cbn [fst snd].
 replace (skipn 8 (Row.put 8 (birth x) ++ Catalog.ref_encode (row x))) with (Catalog.ref_encode (row x));auto.
Qed.
Theorem valid_roundtrip m id parent x : (birth x<Row.bound 8)%N -> Row.fits (row x) -> valid m id parent x -> emit m id parent x=Some (wire x).
Proof. intros B F (M&K&O&D&Z&A&W&L);apply emit_exact;split;[reflexivity|]. unfold recover;rewrite produced_edge by exact B.
 assert (T:CrashFileView.root_ref (CrashFileView.E id (birth x) parent (Catalog.ref_encode (row x)))=Some (shape x,row x)).
 { apply typed_ref;[exact F|exact Z|unfold Catalog.valid,row;cbn [Row.allocation Row.revision Row.payload_len Row.kind];rewrite K;intuition lia|exact (proj1 (proj2 W))]. }
 rewrite T. destruct x as [n m' k [addr alloc [[ty obj v ord owner] len digest]]];cbn [member shape place birth key Frame.identity FilesystemTrace.expected Frame.ty Frame.object Frame.owner Frame.ordinal FilesystemTrace.allocation] in *;subst m' ty obj owner ord.
 unfold FilesystemTrace.root,FilesystemTrace.at_ref,row,key;cbn [CrashFileView.dataset CrashFileView.inode Row.offset Row.revision Row.allocation Row.payload_len Row.digest place birth Frame.declared Frame.digest Frame.identity Frame.version FilesystemTrace.expected FilesystemTrace.address FilesystemTrace.allocation];now rewrite Nat2N.id. Qed.

Definition table m id parent xs := match PoolTrace.collect (emit m id parent) xs with None=>None|Some rows=>Leaf.encode_flat Leaf.format1_payload Inodes.tree_tag Inodes.stride (concat rows) end.
Lemma wire_width x : length (Frame.digest (FilesystemTrace.expected (place x)))=32 -> length (wire x)=Inodes.stride.
Proof. intro D;unfold wire,LinkedRows.write_inode;cbn [fst snd];rewrite length_app,Row.put_length. unfold Catalog.ref_encode;rewrite Row.pack_length;[reflexivity|].
 intros f;destruct f;try apply Row.put_length;exact D. Qed.
Lemma recovered_rows m id parent xs rows : PoolTrace.collect (emit m id parent) xs=Some rows ->
 rows=map wire xs /\ PoolTrace.collect (recover m id parent) rows=Some xs.
Proof. rewrite PoolTrace.collect_exact. induction 1;[split;reflexivity|]. apply emit_exact in H as [-> R];destruct IHForall2 as [-> Read];cbn [map PoolTrace.collect];rewrite R,Read;auto. Qed.
Theorem table_roundtrip m id parent xs bytes : Forall (fun x=>length (Frame.digest (FilesystemTrace.expected (place x)))=32) xs ->
 table m id parent xs=Some bytes -> Leaf.decode Leaf.format1_payload Inodes.tree_tag Inodes.stride bytes=Some (map wire xs) /\
 PoolTrace.collect (recover m id parent) (map wire xs)=Some xs.
Proof. intros D;unfold table. destruct (PoolTrace.collect _ _) as [rows|] eqn:C;try discriminate.
 destruct (recovered_rows _ _ _ _ _ C) as [-> R]. assert (U:Leaf.uniform Inodes.stride (map wire xs)).
 { unfold Leaf.uniform;rewrite Forall_map;eapply Forall_impl;[|exact D];intros x H;now apply wire_width. }
 destruct (Leaf.rows_split _ _ U) as [_ Len];unfold Leaf.encode_flat;rewrite Len,Nat.div_mul,Nat.Div0.mod_mul by discriminate.
 cbn [Nat.eqb andb];destruct (length (map wire xs)<=?Leaf.limit Leaf.format1_payload Inodes.stride) eqn:L;try discriminate.
 intros [= <-];split;[apply Leaf.leaf_roundtrip;[apply (NamespacePath.profile NamespacePath.Inodes)|exact U|now apply Nat.leb_le]|exact R]. Qed.
Theorem any_bad_row_refuses m id parent pre x post : recover m id parent (wire x)<>Some x -> table m id parent (pre++x::post)=None.
Proof. intro Bad;unfold table;destruct (PoolTrace.collect _ _) as [rows|] eqn:C;[|reflexivity].
 assert (I:In x (pre++x::post)) by (apply in_or_app;right;now left). destruct (PoolTrace.every_occurrence _ _ _ x C I) as (b&_&E).
 apply emit_exact in E as [-> R];contradiction. Qed.
End Equal.
