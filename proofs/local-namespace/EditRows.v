(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.
Require Import EditReuse EditPreflight FileKey.
Import ListNotations.

Definition choose {T} (retained hole rebuild:T) (s:staging) :=
  match s with Retain=>retained | Sparse=>hole | Build=>rebuild end.
Section Rows.
Context {Ref Bytes Wire:Type}.
Inductive chunk := Data (r:Ref) | Hole (width:nat).
Inductive entry := Ready (c:chunk) | Rebuild (b:Bytes).
Variables (route:nat->staging) (prior:nat->Ref) (width:nat->nat) (bytes:nat->Bytes).
Definition at_slot i := choose (Ready (Data (prior i))) (Ready (Hole (width i))) (Rebuild (bytes i)) (route i).
(* The preflight source visits the old tail too. It verifies those slots but
   produces no row for them. All three live cases produce exactly one row. *)
Definition visit count i := if i <? count then [at_slot i] else [].
Definition prepared old count := flat_map (visit count) (seq 0 (Nat.max old count)).
Lemma inside count start len : start+len<=count -> flat_map (visit count) (seq start len)=map at_slot (seq start len).
Proof. revert start; induction len; intros start B; cbn [seq flat_map map]; auto.
 unfold visit at 1; destruct (Nat.ltb_spec start count); [cbn; f_equal; apply IHlen; lia|lia]. Qed.
Lemma outside count start len : count<=start -> flat_map (visit count) (seq start len)=[].
Proof. revert start; induction len; intros start B; cbn [seq flat_map]; auto.
 unfold visit at 1; destruct (Nat.ltb_spec start count); [lia|apply IHlen; lia]. Qed.
Theorem prepared_slots old count : prepared old count=map at_slot (seq 0 count).
Proof. unfold prepared. replace (Nat.max old count) with (count+(Nat.max old count-count)) by lia.
 rewrite seq_app,flat_map_app,inside,outside,app_nil_r by lia; reflexivity. Qed.
Definition is_build e := match e with Rebuild _=>true | _=>false end.
Lemma prepared_rebuilds ids : filter (fun i=>is_build (at_slot i)) ids=pending (fun i=>Some (route i)) ids.
Proof. unfold pending; apply filter_ext; intro i; unfold at_slot; destruct (route i); reflexivity. Qed.

(* The append primitive can fail. The frame it returns on success is for the
   submitted ordinal and bytes; the proof does not implement its I/O. *)
Variable persist : nat -> Bytes -> option Ref.
Definition dispatch {T} (ready:chunk->T) (build:Bytes->T) e :=
  match e with Ready c=>ready c | Rebuild b=>build b end.
Definition emit i := dispatch (@Some chunk) (fun b=>option_map Data (persist i b)).
Fixpoint assemble i es : option (list chunk) := match es with []=>Some [] | e::rest=>
  match emit i e with None=>None | Some c=>option_map (cons c) (assemble (S i) rest) end end.
Definition expected i := choose (Some (Data (prior i))) (Some (Hole (width i)))
  (option_map Data (persist i (bytes i))) (route i).
Lemma same_slot i : emit i (at_slot i)=expected i.
Proof. unfold at_slot,expected; destruct (route i); reflexivity. Qed.
Lemma sequence_exact start n rows : assemble start (map at_slot (seq start n))=Some rows <->
 Forall2 (fun i c=>expected i=Some c) (seq start n) rows.
Proof. revert start rows; induction n as [|n IH]; intros start rows; cbn [seq map assemble].
 - split; [intros [= <-]; constructor|intro H; inversion H; reflexivity].
 - rewrite same_slot. split.
   + destruct (expected start) as [c|] eqn:C; [|discriminate].
     destruct (assemble (S start) _) as [tail|] eqn:A; cbn; try discriminate.
     intros [= <-]; constructor; [assumption|now apply IH].
   + intro H; inversion H; subst. match goal with H1:expected _=Some _, H2:Forall2 _ _ _ |- _ =>
       rewrite H1, (proj2 (IH _ _) H2); reflexivity end.
Qed.
Theorem indexed_rows old n rows : assemble 0 (prepared old n)=Some rows <->
 Forall2 (fun i c=>expected i=Some c) (seq 0 n) rows.
Proof. rewrite prepared_slots; apply sequence_exact. Qed.
Lemma row_position start n rows j c : Forall2 (fun i r=>expected i=Some r) (seq start n) rows ->
  nth_error rows j=Some c -> expected (start+j)=Some c.
Proof. revert start rows j; induction n; intros start rows j F; inversion F; subst.
 - destruct j; discriminate.
 - destruct j as [|j]; cbn [nth_error]; [intros [= <-]; now rewrite Nat.add_0_r|].
   replace (start+S j) with (S start+j) by lia; eapply IHn; eassumption. Qed.
Variables (ordinal:Ref->nat) (payload:Ref->Bytes).
Hypothesis keep_at : forall i, route i=Retain -> ordinal (prior i)=i.
Hypothesis wrote_at : forall i b r, persist i b=Some r -> ordinal r=i /\ payload r=b.
Theorem owned_row old n rows j c : assemble 0 (prepared old n)=Some rows -> nth_error rows j=Some c ->
 match c with Hole w=>route j=Sparse /\ w=width j | Data r=>ordinal r=j /\
 ((route j=Retain /\ r=prior j) \/ (route j=Build /\ payload r=bytes j)) end.
Proof. intros A At. apply indexed_rows in A. pose proof (row_position 0 n _ _ _ A At) as E.
 change (expected j=Some c) in E. unfold expected in E. destruct (route j) eqn:R; cbn [choose] in E.
 - inversion E; subst; auto.
 - inversion E; subst; auto.
 - destruct (persist j (bytes j)) as [r|] eqn:P; cbn in E; try discriminate.
   inversion E; subst; destruct (wrote_at _ _ _ P); auto. Qed.
Variable encode:chunk->Wire.
(* Reverse accumulators model Rust's paired Vec pushes. *)
Fixpoint collect rows (cache:list chunk) (wire:list Wire) := match rows with
 | []=>(rev cache,rev wire) | c::rest=>collect rest (c::cache) (encode c::wire) end.
Lemma collected rows cache wire : collect rows cache wire=(rev cache++rows,rev wire++map encode rows).
Proof. revert cache wire; induction rows; intros; cbn [collect map]; [now rewrite !app_nil_r|].
 rewrite IHrows; cbn [rev]; rewrite <- !app_assoc; reflexivity. Qed.
Corollary cache_matches_wire rows : collect rows [] []=(rows,map encode rows).
Proof. apply collected. Qed.
End Rows.

(* The row omits the child ordinal. Recovery supplies the row position to the
   canonical key constructor, so even identical payload bytes at a different
   authenticated position cannot satisfy the expected header. *)
Lemma misplaced_header {D I O V K A:Type} (object:I->O) (d:D) i (v:V) (kind:K) (a b:A) :
  a<>b -> build object d i v kind a <> build object d i v kind b.
Proof. unfold build; congruence. Qed.
