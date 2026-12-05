(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia Sorting.Sorted.
Require Names Row Catalog Leaf Frame.
Import ListNotations.
Local Open Scope bool_scope.

(* The directory can have many names for one inode. This interface describes
   iteration of the set of linked inode births; it does not count names. *)
Definition enumeration (ns:list Names.entry) ids := StronglySorted N.lt ids /\
 forall n, In n ids <-> In n (map Names.inode ns).
Lemma same_sorted (xs ys:list N) : StronglySorted N.lt xs -> StronglySorted N.lt ys ->
 (forall n, In n xs <-> In n ys) -> xs=ys.
Proof. intro X;revert ys;induction X as [|x xs S IH A];intros [|y ys] Y E;auto.
 - specialize (E y);cbn in E;tauto.
 - specialize (E x);cbn in E;tauto.
 - inversion Y as [|? ? T B];subst. assert (H:x=y).
   { destruct (N.eq_dec x y) as [H|H];auto. assert (I:In x ys) by (destruct (proj1 (E x) (or_introl eq_refl));congruence || assumption).
     assert (J:In y xs) by (destruct (proj2 (E y) (or_introl eq_refl));congruence || assumption).
     rewrite Forall_forall in A,B;specialize (A _ J);specialize (B _ I);lia. }
   subst y;f_equal;apply IH;auto. intro n;specialize (E n);cbn in E. destruct (N.eq_dec x n) as [<-|D];[|tauto].
   rewrite Forall_forall in A,B;split;intro I;[specialize (A _ I)|specialize (B _ I)];lia. Qed.

Definition width:=8. Definition stride:=width+Row.span Row.ref_fields. Definition tree_tag:=7.
Record entry := E { birth:N; place:Row.row }.
Definition born e := ((0<?birth e) && (birth e<=?Row.revision (place e)))%N.
Definition write_row e := Row.put width (birth e) ++ Catalog.ref_encode (place e).
Definition decode parent b := let n:=Row.get (firstn width b) in
 match Catalog.ref_decode parent Catalog.max_payload (Frame.code Frame.Data) (skipn width b) with
 | Some r=>let e:=E n r in if born e then Some e else None | None=>None end.
Definition well_formed parent e := Row.fits (place e) /\ Row.ordinal (place e)=0%N /\
 Catalog.valid parent Catalog.max_payload (Frame.code Frame.Data) (place e) /\ (0<birth e<=Row.revision (place e))%N.
Lemma decode_encoded p e : well_formed p e -> decode p (write_row e)=Some e.
Proof. destruct e as [n r];intros (F&O&V&Lo&Hi);unfold decode,write_row;cbn [birth place].
 assert (Cut:forall rest:list N, firstn width (Row.put width n++rest)=Row.put width n /\ skipn width (Row.put width n++rest)=rest).
 { intro rest;split;[erewrite <-Row.put_length at 1;apply Names.take_head|erewrite <-Row.put_length at 1;apply Names.drop_head]. }
 destruct (Cut (Catalog.ref_encode r)) as [Take Drop];rewrite Take,Drop.
 assert (N:(n<Row.bound width)%N) by (destruct F as [B _];specialize (B Row.Revision);change (Row.revision r<Row.bound 8)%N in B;change (n<Row.bound 8)%N;change (n<=Row.revision r)%N in Hi;exact (N.le_lt_trans _ _ _ Hi B)).
 rewrite Row.get_put by exact N. assert (D:Catalog.ref_decode p Catalog.max_payload (Frame.code Frame.Data) (Catalog.ref_encode r)=Some r).
 { apply Catalog.ref_decode_exact;split;[apply Row.pack_length,Row.parts_shaped;assumption|split;[apply Catalog.ref_roundtrip|];assumption]. }
 rewrite D;unfold born;cbn [birth place] in Lo,Hi |- *;rewrite (proj2 (N.ltb_lt _ _) Lo),(proj2 (N.leb_le _ _) Hi);reflexivity. Qed.
Lemma decoded_graph p b e : decode p b=Some e -> (0<birth e<=Row.revision (place e))%N /\
 Catalog.valid p Catalog.max_payload (Frame.code Frame.Data) (place e).
Proof. unfold decode;destruct (Catalog.ref_decode _ _ _ _) as [r|] eqn:R;try discriminate.
 destruct (born _) eqn:B;try discriminate;intros [= <-]. apply Catalog.ref_decode_exact in R as (_&_&V).
 unfold born in B;apply Bool.andb_true_iff in B as [L H];apply N.ltb_lt in L;apply N.leb_le in H;cbn [birth place] in *;unfold Catalog.valid in *;intuition lia. Qed.

(* Walk the sorted set and the decoded table together. Seeing the end of one
   side early is an error, not success on a common prefix. *)
Inductive checked (p:N) (verify:entry->bool) : list N->list (list N)->list entry->Prop :=
| End : checked p verify [] [] []
| One n ids b bs e es : decode p b=Some e -> n=birth e -> verify e=true ->
 checked p verify ids bs es -> checked p verify (n::ids) (b::bs) (e::es).
Fixpoint walk p verify ids rows := match ids,rows with [],[]=>Some [] | n::rest,b::bs=>
 match decode p b with None=>None|Some e=>if (n=?birth e)%N && verify e then
 match walk p verify rest bs with None=>None|Some es=>Some (e::es) end else None end | _,_=>None end.
Theorem walk_exact p f ids bs es : walk p f ids bs=Some es <-> checked p f ids bs es.
Proof. split.
 - revert bs es;induction ids as [|n ids IH];intros [|b bs] es;cbn [walk];try discriminate;[intros [= <-];constructor|].
   destruct (decode p b) as [e|] eqn:D;try discriminate;destruct (_ && _) eqn:G;try discriminate.
   destruct (walk p f ids bs) as [rest|] eqn:R;try discriminate;intros [= <-];apply Bool.andb_true_iff in G as [N F];apply N.eqb_eq in N;econstructor;eauto.
 - induction 1;cbn [walk];auto;subst;rewrite H,N.eqb_refl,H1,IHchecked;reflexivity. Qed.
Lemma accepted_ids p f ids bs es : checked p f ids bs es -> map birth es=ids /\ Forall (fun e=>f e=true) es.
Proof. induction 1 as [|n ids b bs e es D -> F C [M V]];cbn;split;auto using Forall_nil,Forall_cons;now rewrite M. Qed.
Theorem coverage p f ns ids bs es : enumeration ns ids -> walk p f ids bs=Some es ->
 enumeration ns (map birth es) /\ Forall (fun e=>f e=true) es.
Proof. intros E W.
 apply walk_exact in W;destruct (accepted_ids _ _ _ _ _ W) as [M V];rewrite M;auto. Qed.
Lemma walk_written p f es : Forall (well_formed p) es -> Forall (fun e=>f e=true) es ->
 walk p f (map birth es) (map write_row es)=Some es.
Proof. induction 1 as [|e es W T IH];intro V;cbn [map walk];auto. inversion V;subst;rewrite decode_encoded,N.eqb_refl by exact W;cbn;rewrite H1,IH by assumption;reflexivity. Qed.
Theorem complete_table p f ns ids es : enumeration ns ids -> enumeration ns (map birth es) ->
 Forall (well_formed p) es -> Forall (fun e=>f e=true) es -> walk p f ids (map write_row es)=Some es.
Proof. intros [S I] [T J] W V;assert (ids=map birth es) as -> by (apply same_sorted;auto;intro n;rewrite I,J;tauto);now apply walk_written. Qed.

Definition prefix := [84;73;68;69;73;78;79;0]%N.
Definition object n := prefix++Row.put width n.
Definition key dataset n v := Frame.K Frame.Data (object n) v 0 dataset.
Definition expected dataset e := Frame.Ref (key dataset (birth e) (Row.revision (place e)))
 (N.to_nat (Row.payload_len (place e))) (Row.digest (place e)).
Theorem child_bound hash dataset e bytes payload : Frame.typed (Frame.identity (expected dataset e)) ->
 Frame.verify hash (expected dataset e) bytes=Some payload ->
 Frame.region (firstn Frame.head_size bytes) Frame.Object=object (birth e) /\
 Frame.region (firstn Frame.head_size bytes) Frame.Dataset=dataset /\
 Frame.region (firstn Frame.head_size bytes) Frame.Version=Row.put 8 (Row.revision (place e)) /\ hash bytes=Row.digest (place e).
Proof. intros T V. pose proof (Frame.accepted_field _ _ _ _ Frame.Object T V);pose proof (Frame.accepted_field _ _ _ _ Frame.Dataset T V);pose proof (Frame.accepted_field _ _ _ _ Frame.Version T V);apply Frame.verify_checks in V as (_&_&_&_&D&_);cbn in *;auto. Qed.

From Stdlib Require Import MSets.MSetList Structures.OrdersEx.
Module BirthSet := MSetList.Make N_as_OT.
Fixpoint linked ns := match ns with []=>BirthSet.empty|e::rest=>BirthSet.add (Names.inode e) (linked rest) end.
Lemma linked_names n ns : BirthSet.In n (linked ns) <-> In n (map Names.inode ns).
Proof. induction ns;cbn [linked map In];[split;[apply BirthSet.empty_spec|tauto]|rewrite BirthSet.add_spec,IHns;intuition congruence]. Qed.
Lemma enumerated ns : enumeration ns (BirthSet.elements (linked ns)).
Proof. split.
 - apply Sorted_StronglySorted;[exact N.lt_trans|exact (BirthSet.elements_spec2 _)].
 - intro n;rewrite <-linked_names,<-BirthSet.elements_spec1,InA_alt;split;[intro I;exists n;auto|intros (x&->&I);exact I]. Qed.

Definition recover dir_parent table_parent f names_wire inode_wire :=
 match Names.recover dir_parent names_wire, Leaf.decode Frame.maximum tree_tag stride inode_wire with
 | Some ns, Some rows => match walk table_parent f (BirthSet.elements (linked ns)) rows with
                         | Some es=>Some (ns,es) | None=>None end
 | _,_ => None end.
Theorem recovered_exact dp tp f names_wire inode_wire ns es : recover dp tp f names_wire inode_wire=Some (ns,es) ->
 enumeration ns (map birth es) /\ Forall (fun e=>f e=true) es.
Proof. unfold recover;destruct (Names.recover _ _) as [n|];try discriminate;destruct (Leaf.decode _ _ _ _) as [r|];try discriminate;
 destruct (walk _ _ _ _) eqn:W;try discriminate;intros [= <- <-];exact (coverage _ _ _ _ _ _ (enumerated _) W). Qed.

(* The adapter may reject an edge for additional liveness constraints. It may
   not accept one without reading the data at the parent-specified location. *)
Inductive child_step := Live | Read.
Definition child_steps := [Live;Read].
Definition data_read hash raw member size dataset e := Frame.read_frame hash raw member size member
 (Row.allocation (place e)) (Row.offset (place e)) (expected dataset e).
Definition validates hash raw member size dataset live e := forallb (fun step => match step with
 | Live=>live e | Read=>match data_read hash raw member size dataset e with Some _=>true|None=>false end end) child_steps.
Theorem linked_child_image hash raw member size dataset live dp tp names_wire inode_wire ns es e :
 Frame.layout size -> Frame.typed (Frame.identity (expected dataset e)) ->
 recover dp tp (validates hash raw member size dataset live) names_wire inode_wire=Some (ns,es) -> In e es ->
 live e=true /\ exists bytes payload, raw (Row.offset (place e))=Some bytes /\
 bytes=Frame.image (key dataset (birth e) (Row.revision (place e))) payload /\ hash bytes=Row.digest (place e).
Proof. intros L T R I;apply recovered_exact in R as [_ V];rewrite Forall_forall in V;specialize (V e I).
 unfold validates,child_steps in V;cbn [forallb] in V;rewrite Bool.andb_true_iff in V;destruct V as [H V];split;auto.
 destruct (data_read hash raw member size dataset e) as [p|] eqn:D;try discriminate;unfold data_read in D.
 apply ((proj1 (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L T))) in D as (_&_&_&_&_&b&B&_&_&Img&Digest);exists b,p;auto. Qed.

Theorem write_read_tables dp tp f ns es : Names.writable dp None ns ->
 length ns<=Leaf.limit Frame.maximum Names.stride -> enumeration ns (map birth es) ->
 Forall (well_formed tp) es -> Forall (fun e=>f e=true) es -> length es<=Leaf.limit Frame.maximum stride ->
 recover dp tp f (Leaf.encode Names.tree_tag Names.stride (map Names.encode ns))
 (Leaf.encode tree_tag stride (map write_row es))=Some (ns,es).
Proof. intros W LN E F V LE;unfold recover;rewrite Names.leaf_inverse by assumption.
 assert (U:Leaf.uniform stride (map write_row es)).
 { unfold Leaf.uniform;rewrite Forall_map;apply Forall_forall;intros e I;rewrite Forall_forall in F;destruct (F _ I) as [Fit _].
   unfold write_row,Catalog.ref_encode,stride. rewrite length_app,Row.put_length,(Row.pack_length _ _ (Row.parts_shaped _ Fit)). reflexivity. }
 rewrite Leaf.leaf_roundtrip;[now rewrite (complete_table _ _ _ _ _ (enumerated ns) E F V)|unfold Leaf.profile;repeat split;first [apply Nat.ltb_lt;reflexivity|apply Nat.leb_le;reflexivity]|exact U|now rewrite length_map]. Qed.
