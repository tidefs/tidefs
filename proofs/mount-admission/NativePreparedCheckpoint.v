(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The application computes and checks an exact successor, not merely a
   higher generation. These booleans stand for independently checked wire,
   authority, and keyed filesystem evidence. They are not I/O axioms. *)
Record Evidence := {
  exact_old_pair : bool;
  exact_next_witness : bool;
  witnessed_root_and_receipt : bool;
  same_pool_except_exact_transition : bool;
  exact_graph_of_acknowledged_log : bool;
}.

Definition may_repair (e : Evidence) : bool :=
  exact_old_pair e && exact_next_witness e && witnessed_root_and_receipt e &&
  same_pool_except_exact_transition e && exact_graph_of_acknowledged_log e.

Theorem repair_requires_every_check e : may_repair e = true ->
  exact_old_pair e = true /\ exact_next_witness e = true /\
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
