(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Exact already encoded nodes, not input keys or similar key prefixes.
   An implementation must bind equality to the typed object identity and
   verify exact bytes before it reuses a placement. Framing is an external
   upper bound for this placement, not a byte claim proved by this model. *)
Section ExactPlan.
  Context {Node : Type}.
  Variable node_eq : forall x y : Node, {x = y} + {x <> y}.
  Variable framed_cost : Node -> nat.

  Fixpoint charge (nodes : list Node) : nat :=
    match nodes with [] => 0 | n :: rest => framed_cost n + charge rest end.

  Definition plan nodes := nodup node_eq nodes.

  Theorem plan_preserves_exact_nodes nodes node :
    In node (plan nodes) <-> In node nodes.
  Proof. unfold plan. apply nodup_In. Qed.

  Theorem plan_places_each_node_once nodes : NoDup (plan nodes).
  Proof. unfold plan. apply NoDup_nodup. Qed.

  Theorem sharing_does_not_increase_node_charge nodes :
    charge (plan nodes) <= charge nodes.
  Proof.
    unfold plan. induction nodes as [|n rest IH]; simpl; [lia|].
    destruct (in_dec node_eq n rest); simpl; lia.
  Qed.

  (* A coalesced turn can spend its own escrow only. The caller must fund
     the fixed control work and all remaining rows before issuing it. *)
  Theorem selected_turn_keeps_held_and_suffix free held suffix turn_control prefix_budget nodes :
    held + suffix + prefix_budget <= free ->
    turn_control + charge nodes <= prefix_budget ->
    held + suffix <= free - (turn_control + charge (plan nodes)).
  Proof. intros. pose proof (sharing_does_not_increase_node_charge nodes). lia. Qed.
End ExactPlan.

(* A large member window cannot make an over-cap turn admissible, and a
   turn below the cap cannot spend the suffix's remaining obligations. *)
Definition admits max_objects max_prepare objects prepare available held suffix full :=
  objects <= max_objects /\ prepare <= max_prepare /\ held + suffix + full <= available.

Theorem turn_over_prepare_cap_refuses ncap bcap n prepare available held suffix full :
  bcap < prepare -> ~ admits ncap bcap n prepare available held suffix full.
Proof. unfold admits; lia. Qed.

Theorem turn_under_caps_can_still_require_a_refusal ncap bcap n prepare available held suffix full :
  n <= ncap -> prepare <= bcap -> available < held + suffix + full ->
  ~ admits ncap bcap n prepare available held suffix full.
Proof. unfold admits; lia. Qed.

Print Assumptions plan_preserves_exact_nodes.
Print Assumptions plan_places_each_node_once.
Print Assumptions sharing_does_not_increase_node_charge.
Print Assumptions selected_turn_keeps_held_and_suffix.
Print Assumptions turn_over_prepare_cap_refuses.
Print Assumptions turn_under_caps_can_still_require_a_refusal.
