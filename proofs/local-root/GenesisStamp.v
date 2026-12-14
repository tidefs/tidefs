(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool NArith.NArith Lists.List Strings.String Numbers.DecimalString.
Require HeldMirrors.
Import ListNotations.
(* One locked owner's post-publication scan. Decoding the two slots, electing
   the tip and walking its graph are inputs, not proofs about host I/O. *)
Definition shape {A} (both:A->A->A) (first empty snapshots frontier:A) :=
 both first (both empty (both snapshots frontier)).
Definition vacant {A} (xs:list A) := match xs with []=>true | _=>false end.
Lemma vacant_exact {A} (xs:list A) : vacant xs=true <-> xs=[].
Proof. destruct xs;cbn;intuition congruence. Qed.
Definition initial_frames := 3%N.
Section Scan.
Context {Root Record Row Snap:Type} (root:Record->Root)
 (eqr:forall a b:Root,{a=b}+{a<>b}) (eqd:forall a b:Record,{a=b}+{a<>b})
 (p b:Root->option Record) (generation:Root->N) (base block cursor:N)
 (graph:Root->option (list Row * list Snap * N)).
Definition formatted_end := (base+initial_frames*block)%N.
Definition receipt held tip :=
 if HeldMirrors.tip_ok root eqr eqd p b held tip then
 match graph tip with Some (rows,snaps,n) =>
 if N.eqb n cursor && shape andb (N.eqb (generation tip) 1) (vacant rows)
    (vacant snaps) (N.eqb n formatted_end) then Some tip else None
 | None=>None end else None.
Theorem receipt_exact held tip r : receipt held tip=Some r <->
 r=tip /\ tip=held /\ HeldMirrors.copies root p b tip /\ generation tip=1%N /\
 graph tip=Some ([],[],formatted_end) /\ cursor=formatted_end.
Proof.
 unfold receipt;destruct (HeldMirrors.tip_ok root eqr eqd p b held tip) eqn:T.
 - apply HeldMirrors.tip_exact in T as [H C].
   destruct (graph tip) as [[[rows snaps] n]|] eqn:G;[|intuition discriminate].
   unfold shape;destruct (_ && _) eqn:S.
   + rewrite !andb_true_iff,!N.eqb_eq,!vacant_exact in S.
     destruct S as [N [F [R [L E]]]];subst;intuition congruence.
   + split;[discriminate|intros (_&_&_&F&E&N)];inversion E;subst.
     rewrite F,!N.eqb_refl in S;discriminate.
 - split;[discriminate|intros (_&H&C&_)];exfalso.
   pose proof (proj2 (HeldMirrors.tip_exact root eqr eqd p b held tip) (conj H C));congruence.
Qed.
Theorem missing_copy held tip : p tip=None \/ b tip=None -> receipt held tip=None.
Proof. intros L;destruct (receipt held tip) eqn:E;auto.
 apply receipt_exact in E as (_&_&(d&P&B&_)&_);intuition congruence. Qed.
End Scan.
Local Open Scope string_scope.
Definition code := "{ const { assert!(GENESIS_FRAMES == " ++ NilZero.string_of_uint (N.to_uint initial_frames) ++ "); } " ++ shape (fun a b=>a++" && "++b) "view.stamp().generation == NonZeroU64::MIN"
 "view.catalog.is_empty()" "view.snapshots.is_empty()" "view.first_free == LABEL_AREA_BYTES + GENESIS_FRAMES * BLOCK" ++ " }".
Set Printing Width 1000.
Redirect "genesis-stamp" Eval vm_compute in code.

(* Empty exclusive file. A zeroing write or its barrier may fail after some
   blocks were written, but neither identity nor genesis has been offered.
   The adapter's exclusive open and completed-I/O semantics are assumptions. *)
Definition initialize_before_labels_with {A : Type}
    (sequence : A -> A -> A) open_new zero_bytes stable labels :=
  sequence open_new (sequence (sequence zero_bytes stable) labels).
Definition initialize_before_labels := @initialize_before_labels_with bool andb.

Theorem initialized_labels_exact fresh zeroed stable labeled :
  initialize_before_labels fresh zeroed stable labeled = true <->
    fresh=true /\ zeroed=true /\ stable=true /\ labeled=true.
Proof. unfold initialize_before_labels, initialize_before_labels_with.
  rewrite !andb_true_iff; tauto. Qed.

Theorem interrupted_zero_never_labels fresh zeroed stable labeled :
  zeroed=false \/ stable=false ->
  initialize_before_labels fresh zeroed stable labeled = false.
Proof. intros H. destruct (initialize_before_labels fresh zeroed stable labeled) eqn:E;
  try reflexivity. apply initialized_labels_exact in E as (_ & Z & S & _).
  destruct H as [F|F]; congruence. Qed.

(* Existing host code acquires the exclusive new file; this checked sequence
   is the new zero-and-stabilize boundary before entering the label writer. *)
Definition initialize_new_zeroes_code := initialize_before_labels_with
  (fun a b => a ++ b) "{ " "zero_member(&file, size)?; "
  "file.sync_data()?; " "}".
Redirect "initialize-new-zeroes" Eval vm_compute in initialize_new_zeroes_code.

(* Unit conversion is a preflight: an invalid size cannot reach member
   creation. A later error has no genesis receipt, not a no-write promise. *)
Inductive create_report := InvalidSize | CreateFailed | GenesisConfirmed.
Definition create_result (size_valid genesis_verified : bool) :=
  if size_valid then
    if genesis_verified then GenesisConfirmed else CreateFailed
  else InvalidSize.

Theorem create_receipt_requires_valid_size_and_verified_genesis size_valid genesis_verified :
  create_result size_valid genesis_verified = GenesisConfirmed ->
  size_valid = true /\ genesis_verified = true.
Proof. destruct size_valid, genesis_verified; cbn; intuition discriminate. Qed.

Print Assumptions create_receipt_requires_valid_size_and_verified_genesis.

(* Once the member has verified genesis, receipt delivery is a separate
   outcome. Failed output keeps the exact identity and stamp available. *)
Definition deliver_genesis_receipt {Identity Stamp : Type}
    (verified : option (Identity * Stamp)) (written flushed : bool) :=
  match verified with
  | None => (false, None)
  | Some receipt =>
      if written && flushed then (true, None) else (false, Some receipt)
  end.

Theorem failed_genesis_receipt_preserves_verified_creation
    {Identity Stamp : Type} (id : Identity) (stamp : Stamp) written flushed :
  written = false \/ flushed = false ->
  deliver_genesis_receipt (Some (id, stamp)) written flushed =
    (false, Some (id, stamp)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_genesis_receipt_preserves_verified_creation.
