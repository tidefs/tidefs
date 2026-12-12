(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The application computes and checks an exact successor, not merely a
   higher generation. These booleans stand for independently checked wire,
   authority, and keyed filesystem evidence. They are not I/O axioms. *)
Record Evidence := {
  exact_predecessor_copies : bool;
  exact_next_witness : bool;
  witnessed_root_and_receipt : bool;
  same_pool_except_exact_transition : bool;
  exact_graph_of_acknowledged_log : bool;
}.

Definition may_repair (e : Evidence) : bool :=
  exact_predecessor_copies e && exact_next_witness e && witnessed_root_and_receipt e &&
  same_pool_except_exact_transition e && exact_graph_of_acknowledged_log e.

Theorem repair_requires_every_check e : may_repair e = true ->
  exact_predecessor_copies e = true /\ exact_next_witness e = true /\
  witnessed_root_and_receipt e = true /\
  same_pool_except_exact_transition e = true /\
  exact_graph_of_acknowledged_log e = true.
Proof. unfold may_repair. repeat rewrite andb_true_iff. tauto. Qed.

Theorem unwitnessed_or_bad_dependency_cannot_repair e :
  exact_next_witness e = false \/ exact_graph_of_acknowledged_log e = false ->
  may_repair e = false.
Proof.
  destruct (may_repair e) eqn:H; [|easy].
  apply repair_requires_every_check in H. intuition congruence.
Qed.

Section Cut.
Context {File : Type}.
Variable last_acknowledged : File.
Variable predecessor_plus_log : File.
Variable prepared_bytes : File.

Inductive Cut := BeforeNormal | OneNormal | BothNormals.
Definition chooses_prepared (c : Cut) :=
  match c with BeforeNormal => false | _ => true end.
Definition cold_read (c : Cut) :=
  if chooses_prepared c then prepared_bytes else predecessor_plus_log.

Theorem any_repair_cut_preserves_acknowledged_state :
  predecessor_plus_log = last_acknowledged ->
  prepared_bytes = last_acknowledged ->
  forall c, cold_read c = last_acknowledged.
Proof. intros Hprev Hnext []; assumption. Qed.

(* Repair is idempotent on a settled image, and one selected normal
   cannot be replaced by the predecessor. *)
Definition seal_next (c : Cut) :=
  match c with BeforeNormal => OneNormal | _ => BothNormals end.

Theorem never_roll_back_a_selected_checkpoint c :
  chooses_prepared c = true -> chooses_prepared (seal_next c) = true.
Proof. destruct c; simpl; congruence. Qed.

Theorem two_selector_steps_settle c : seal_next (seal_next c) = BothNormals.
Proof. now destruct c. Qed.
End Cut.

Print Assumptions repair_requires_every_check.
Print Assumptions unwitnessed_or_bad_dependency_cannot_repair.
Print Assumptions any_repair_cut_preserves_acknowledged_state.
Print Assumptions never_roll_back_a_selected_checkpoint.
Print Assumptions two_selector_steps_settle.

(* Slots are ordered by the successor parity, not by physical offset.
   A checked witness is the exact successor birth of the stale normal.
   A torn normal, a different birth, and a successor in the mate first
   are deliberately outside this transition. *)
Definition accepts_copies (old next : nat) (first mate witness : option nat) :=
  match first, mate, witness with
  | Some f, Some m, Some w =>
      (Nat.eqb f old || Nat.eqb f next) && Nat.eqb m old && Nat.eqb w next
  | _, _, _ => false
  end.

Theorem one_normal_requires_ordered_survivors old next first mate witness :
  old <> next -> accepts_copies old next first mate witness = true ->
  first = Some next -> mate = Some old /\ witness = Some next.
Proof.
  intros Hneq H Hfirst. subst first.
  destruct mate as [m|], witness as [w|]; try discriminate.
  unfold accepts_copies in H. repeat rewrite andb_true_iff in H.
  destruct H as [[_ Hm] Hw]. apply Nat.eqb_eq in Hm, Hw. now subst.
Qed.

Theorem never_repairs_mate_first old next : old <> next ->
  accepts_copies old next (Some old) (Some next) (Some next) = false.
Proof.
  intros Hneq. unfold accepts_copies.
  rewrite Nat.eqb_refl. assert (H : Nat.eqb next old = false).
  { apply Nat.eqb_neq. intuition. } now rewrite H.
Qed.

Definition repair_normals old next first mate witness :=
  if accepts_copies old next first mate witness then
    (Some next, Some next, witness)
  else (first, mate, witness).

Theorem finishing_one_normal_changes_only_mate old next :
  repair_normals old next (Some next) (Some old) (Some next) =
  (Some next, Some next, Some next).
Proof. unfold repair_normals, accepts_copies. now rewrite !Nat.eqb_refl, orb_true_r. Qed.

Theorem settled_does_not_change old next :
  repair_normals old next (Some next) (Some next) (Some next) =
  (Some next, Some next, Some next).
Proof. unfold repair_normals. now destruct (accepts_copies old next _ _ _). Qed.

Print Assumptions one_normal_requires_ordered_survivors.
Print Assumptions never_repairs_mate_first.
Print Assumptions finishing_one_normal_changes_only_mate.
Print Assumptions settled_does_not_change.
