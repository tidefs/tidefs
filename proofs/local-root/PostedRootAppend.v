(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The provider may transfer the exact bytes but it has no selection
   authority. The owner checks the witness and performs both barriers. *)
Inductive phase := Pending | Received | Prepared | Selected | Fenced.
Inductive status := Waiting | Exact | Lost.

Definition rejoin (s : status) (same_owner_tail : bool) :=
  if same_owner_tail then
    match s with Waiting => Pending | Exact => Received | Lost => Fenced end
  else Fenced.

Definition prepare (p : phase) stop_before barrier stop_after witness prefix :=
  match p with
  | Received => if stop_before && barrier && stop_after && witness && prefix
                then Prepared else Fenced
  | _ => p
  end.

Definition select (p : phase) (durable_normals : bool) :=
  match p with
  | Prepared => if durable_normals then Selected else Fenced
  | _ => p
  end.

Theorem no_selection_without_exact_status_and_both_barriers
    s exact stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin s exact) stop_before barrier stop_after witness prefix) durable_normals = Selected ->
  s = Exact /\ exact = true /\ stop_before = true /\ barrier = true /\
  stop_after = true /\ witness = true /\ prefix = true /\ durable_normals = true.
Proof.
  destruct s, exact, stop_before, barrier, stop_after, witness, prefix, durable_normals;
    simpl; intros; try discriminate; repeat split.
Qed.

Theorem late_success_cannot_select_after_loss stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin Lost true) stop_before barrier stop_after witness prefix) durable_normals = Fenced.
Proof. reflexivity. Qed.

Theorem no_durability_effect_from_a_nonterminal_reply stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin Waiting true) stop_before barrier stop_after witness prefix) durable_normals = Pending.
Proof. reflexivity. Qed.

Print Assumptions no_selection_without_exact_status_and_both_barriers.
Print Assumptions late_success_cannot_select_after_loss.
Print Assumptions no_durability_effect_from_a_nonterminal_reply.
