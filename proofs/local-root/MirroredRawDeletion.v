(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* One already-unheld key.  Every phase installs an ordered prefix on each
   member.  These bits describe a persisted prefix, not submission or I/O. *)
Record member := { prepared : bool; committed : bool; payload : bool;
                   receipt : bool; handoff : bool }.
Definition erased (m : member) := payload m = false /\ receipt m = false.
Definition visible_decision (m : member) := committed m = true /\ handoff m = true.
Definition ordered (a b : member) :=
  ((committed a = true \/ committed b = true) -> prepared a = true /\ prepared b = true) /\
  ((payload a = false \/ receipt a = false \/ payload b = false \/ receipt b = false) ->
    committed a = true /\ committed b = true) /\
  ((handoff a = false \/ handoff b = false) ->
    ((committed a = false /\ committed b = false) \/ (erased a /\ erased b))) /\
  (prepared a = false -> handoff a = false) /\
  (prepared b = false -> handoff b = false).

Theorem no_cleanup_without_decision a b : ordered a b ->
  committed a = false -> committed b = false ->
  payload a = true /\ receipt a = true /\ payload b = true /\ receipt b = true.
Proof.
  intros [_ [H _]] A B. assert (~ (payload a = false \/ receipt a = false \/
     payload b = false \/ receipt b = false)) by (intro F; destruct (H F); congruence).
  destruct (payload a), (receipt a), (payload b), (receipt b); intuition congruence.
Qed.

Theorem committed_never_exposes_receiptless_payload a b : ordered a b ->
  committed a = true \/ committed b = true ->
  (visible_decision a \/ visible_decision b) \/ (erased a /\ erased b).
Proof.
  intros [_ [_ [H _]]] C.
  destruct (handoff a) eqn:A, (handoff b) eqn:B;
    unfold visible_decision; intuition congruence.
Qed.

Theorem forgetting_one_handoff_requires_both_exact_erasures a b : ordered a b ->
  committed a = true \/ committed b = true ->
  handoff a = false \/ handoff b = false -> erased a /\ erased b.
Proof. intros [_ [_ [H _]]] C F. destruct (H F); intuition congruence. Qed.

Print Assumptions no_cleanup_without_decision.
Print Assumptions committed_never_exposes_receiptless_payload.
Print Assumptions forgetting_one_handoff_requires_both_exact_erasures.
