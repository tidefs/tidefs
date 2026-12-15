(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
Require Import PreparedReceiptWitness.

(* This is a cut model for the existing three-copy opener, not a Linux
   I/O model. Before any completed durability boundary, an issued normal
   copy can persist independently of the dependency prefix or the witness.
   The old closure stays exact while allocating a successor. *)
Record cut := image {
  normal_a : copy;
  normal_b : copy;
  prepare_witness : copy;
  successor_exact : bool
}.

Definition recover_cut p :=
  recover (normal_a p) (normal_b p) (prepare_witness p) true
          (successor_exact p).

Inductive co_submitted_cut : cut -> Prop :=
| unordered_completions a b w exact : co_submitted_cut (image a b w exact).

Theorem one_barrier_admits_pre_ack_refusal :
  exists p, co_submitted_cut p /\ recover_cut p = Refuse.
Proof. exists (image New Old Old false). split; [constructor | reflexivity]. Qed.

Theorem durable_dependencies_alone_not_enough :
  exists p, co_submitted_cut p /\ successor_exact p = true /\
            recover_cut p = Refuse.
Proof. exists (image Missing Missing Missing true). split; [constructor | now split]. Qed.

Definition terminal_with_ack p :=
  if successor_exact p then
    match normal_a p, normal_b p, prepare_witness p with
    | New, New, New => true | _, _, _ => false end
  else false.

(* A whole-sector contract is not a transaction contract: no copies are
   torn in this example. The exact same selector triple is also possible
   when just one ordinary selector of a prepared append has landed. *)
Definition observation p := (normal_a p, normal_b p, prepare_witness p).
Theorem atomic_selectors_not_dependency_atomicity :
  let before := image New Old Old false in
  let after := image New Old Old true in
  observation before = observation after /\ recover_cut before = Refuse /\
  recover_cut after = SelectNew /\ terminal_with_ack before = false.
Proof. repeat split. Qed.

(* Once an exact prep and its witness are stable, any activation outcome
   (including both normal writes torn) can use the current recovery rule. *)
Theorem stable_witness_orders_activation a b :
  recover_cut (image a b New true) <> Refuse.
Proof. apply activation_cut_keeps_an_exact_choice. Qed.

(* A different device-provided contract would have to make the closure
   and evidence durable together, not just make sector writes untorn. In
   this idealized cut model it is enough; it is not inferred from flush. *)
Inductive group_cut : cut -> Prop :=
| group_old : group_cut (image Old Old Old false)
| group_new : group_cut (image New New New true).

Theorem dependency_closed_group_uses_existing_reader p :
  group_cut p -> recover_cut p = KeepOld \/ recover_cut p = SelectNew.
Proof. intros H. destruct H; [ now left | now right ]. Qed.
Theorem group_ack_excludes_predecessor p :
  group_cut p -> terminal_with_ack p = true -> recover_cut p = SelectNew.
Proof. intros H Hok. destruct H; [ discriminate | reflexivity ]. Qed.

Print Assumptions one_barrier_admits_pre_ack_refusal.
Print Assumptions durable_dependencies_alone_not_enough.
Print Assumptions atomic_selectors_not_dependency_atomicity.
Print Assumptions stable_witness_orders_activation.
Print Assumptions dependency_closed_group_uses_existing_reader.
Print Assumptions group_ack_excludes_predecessor.
