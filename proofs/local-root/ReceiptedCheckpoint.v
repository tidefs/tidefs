(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

Section Recovery.
Context {Payload : Type}.
(* One admitted member and a current, independently verified receipt.
   A match represents both exact length and digest. Locations passed to the
   search are integrity-checked and in decreasing physical sequence order.
   The append-only member must retain the selected predecessor until another
   receipt is durable. Receipt convergence and media verification are outside
   this model. *)
Variable matches : Payload -> Payload -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Definition read_checkpoint (named : Payload) (indexed : option Payload)
    (prior : list Payload) : option Payload :=
  match indexed with
  | None => None
  | Some latest => if matches named latest then Some latest else find (matches named) prior
  end.

Theorem only_receipted_bytes named indexed prior result :
  read_checkpoint named indexed prior = Some result -> result = named.
Proof.
  destruct indexed as [latest|]; cbn; try discriminate.
  destruct (matches named latest) eqn:M.
  - intros [= <-]. now apply exact.
  - intro R. apply find_some in R as [_ M']. now apply exact.
Qed.

Theorem replacement_payload_without_receipt named latest prior :
  In named prior -> read_checkpoint named (Some latest) prior = Some named.
Proof.
  intros Retained. destruct (read_checkpoint named (Some latest) prior) eqn:R.
  - now apply only_receipted_bytes in R as ->.
  - simpl in R. destruct (matches named latest); try discriminate.
    apply (find_none _ _ R) in Retained.
    assert (matches named named = true) by (apply exact; reflexivity).
    congruence.
Qed.

Theorem replacement_receipt_selects_successor predecessor successor :
  read_checkpoint successor (Some successor) [predecessor] = Some successor.
Proof.
  assert (matches successor successor = true) by (apply exact; reflexivity).
  simpl. now rewrite H.
Qed.
End Recovery.
