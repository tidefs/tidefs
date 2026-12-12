(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.
Require Import VolumeResizePublication.

(* Size, dataset-root identity, committed history head, dependency append
   frontier, and whether the disk is sealed to a particular voter journal.
   Identities model exact authenticated equality, not the hash implementation.
   Import lock and member-label transitions are outside this model. *)
Record selected := Pick {
  capacity : nat; root : nat; history : nat; frontier : nat;
  journal : option nat
}.

Definition valid_local_successor (old next : selected) : bool :=
  match journal old with
  | None => true
  | Some j =>
    match journal next with
    | None => false
    | Some k => (j =? k) && (root old =? root next) && (history old =? history next)
    end
  end.

(* A geometry change replaces the authenticated volume root. A local resize
   cannot advance committed voter history, and validates before staging. *)
Definition attempted_resize (old : selected) (n maps : nat) : selected :=
  Pick n (S (root old)) (history old) (frontier old + maps + 1) (journal old).
Definition decision old n maps credit protected ready choose : phase :=
  step credit protected maps 0 1
    (valid_local_successor old (attempted_resize old n maps) && ready) choose.
Definition outcome old n maps credit protected ready choose : selected :=
  match decision old n maps credit protected ready choose with
  | Selected => attempted_resize old n maps
  | _ => old
  end.

Theorem bound_geometry_refused_before_append old j n maps credit protected ready choose :
  journal old = Some j ->
  appended (decision old n maps credit protected ready choose) = false.
Proof.
  intro H. unfold decision, step, valid_local_successor, attempted_resize; simpl.
  assert (F : (root old =? S (root old)) = false) by (apply Nat.eqb_neq; lia).
  rewrite H, F, Nat.eqb_refl. now destruct (admission credit protected maps 0 1).
Qed.

Theorem bound_geometry_preserves_exact_selection old j n maps credit protected ready choose :
  journal old = Some j -> outcome old n maps credit protected ready choose = old.
Proof.
  intro H. pose proof (bound_geometry_refused_before_append old j n maps credit protected ready choose H) as R.
  unfold outcome. destruct (decision old n maps credit protected ready choose); try reflexivity; discriminate.
Qed.

Theorem unbound_funded_resize_changes_selection old n maps credit protected :
  journal old = None -> protected + maps + 1 <= credit ->
  outcome old n maps credit protected true true = attempted_resize old n maps.
Proof.
  intros H C. unfold outcome, decision, step, valid_local_successor.
  rewrite H. assert (A : admission credit protected maps 0 1 = true)
    by (unfold admission; apply Nat.leb_le; lia).
  now rewrite A.
Qed.

(* A real voter must recover this exact binding and geometry, and prove
   its committed prefix before serving. Equality here does not prove
   possession, media integrity, majority or successful re-election. *)
Definition can_reopen (s : selected) (j limit : nat) : Prop :=
  journal s = Some j /\ capacity s = limit.
Theorem refused_resize_preserves_reopen_admission old j limit n maps credit protected ready choose :
  can_reopen old j limit ->
  can_reopen (outcome old n maps credit protected ready choose) j limit.
Proof.
  intros [J C]. rewrite (bound_geometry_preserves_exact_selection old j _ _ _ _ _ _ J).
  now split.
Qed.

Print Assumptions bound_geometry_refused_before_append.
Print Assumptions bound_geometry_preserves_exact_selection.
Print Assumptions unbound_funded_resize_changes_selection.
Print Assumptions refused_resize_preserves_reopen_admission.
