(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.

(* One selected, isolated filesystem supplies the complete authenticated
   protection set. Scan ordering and byte shape only nominate a candidate. *)
Inductive Graph := Deferred | Damaged | Complete (protected : list nat).

Definition may_omit (graph : Graph) (key : nat)
    (cold typed pair exact quiet : bool) : bool :=
  match graph with
  | Complete keys => cold && typed && pair && exact && quiet &&
      negb (existsb (Nat.eqb key) keys)
  | _ => false
  end.

Theorem no_receiptless_omission graph key cold typed exact quiet :
  may_omit graph key cold typed false exact quiet = false.
Proof. destruct graph, cold, typed; reflexivity. Qed.

Theorem no_partial_or_damaged_graph_omission key cold typed pair exact quiet :
  may_omit Deferred key cold typed pair exact quiet = false /\
  may_omit Damaged key cold typed pair exact quiet = false.
Proof. split; reflexivity. Qed.

Theorem omit_requires_complete_scope_and_exact_current_pair graph key cold typed pair exact quiet :
  may_omit graph key cold typed pair exact quiet = true ->
  exists protected, graph = Complete protected /\ ~ In key protected /\
    cold = true /\ typed = true /\ pair = true /\ exact = true /\ quiet = true.
Proof.
  destruct graph as [| | keys]; cbn; try discriminate.
  rewrite !andb_true_iff, negb_true_iff.
  intros [[[[[C T] P] E] Q] A].
  exists keys. repeat split; try assumption.
  intro H. assert (existsb (Nat.eqb key) keys = true) as B.
  { apply existsb_exists. exists key. split; [exact H | apply Nat.eqb_refl]. }
  congruence.
Qed.

Theorem cold_cut_excludes_new_pair cutoff body receipt :
  body < cutoff -> receipt < cutoff -> ~ (cutoff <= body \/ cutoff <= receipt).
Proof. lia. Qed.

Print Assumptions no_receiptless_omission.
Print Assumptions no_partial_or_damaged_graph_omission.
Print Assumptions omit_requires_complete_scope_and_exact_current_pair.
Print Assumptions cold_cut_excludes_new_pair.
