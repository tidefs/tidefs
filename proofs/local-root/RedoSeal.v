(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia String.
Import ListNotations.

(* A writer never starts a second candidate without confirming the first or
   recovering under exclusive custody. Hash equality denotes exact bytes.
   Filesystem/barrier contract: returning success stabilizes both seals and
   every admitted frame; retiring a root cannot alter the prior protected two. *)
Definition slot (g:nat) := (g mod 4)%nat.
Theorem next_slot_disjoint g : slot (S g) <> slot g /\ slot (S (S g)) <> slot g.
Proof.
  unfold slot.
  pose proof (Nat.mod_upper_bound g 4 ltac:(discriminate)) as B.
  assert (Cases: g mod 4 = 0 \/ g mod 4 = 1 \/ g mod 4 = 2 \/ g mod 4 = 3) by lia.
  split.
  - replace (S g) with (g + 1)%nat by lia.
    rewrite (Nat.Div0.add_mod g 1 4).
    destruct Cases as [H|[H|[H|H]]]; rewrite H; vm_compute; discriminate.
  - replace (S (S g)) with (g + 2)%nat by lia.
    rewrite (Nat.Div0.add_mod g 2 4).
    destruct Cases as [H|[H|[H|H]]]; rewrite H; vm_compute; discriminate.
Qed.

Definition eligible_with {A:Type} (both any:A->A->A) primary backup closure :=
  both (any primary backup) closure.
Definition eligible := eligible_with andb orb.
Definition select g p b closure := if eligible p b closure then S g else g.
Theorem exact_successor g p b closure : select g p b closure = S g <->
  (p = true \/ b = true) /\ closure = true.
Proof. unfold select,eligible,eligible_with; destruct p,b,closure; simpl; intuition (try discriminate; lia). Qed.
Theorem incomplete_keeps_prior g p b : select g p b false = g.
Proof. destruct p,b;reflexivity. Qed.
Theorem confirmed_survives g : select g true true true = S g.
Proof. reflexivity. Qed.
Theorem either_matching_seal_suffices g :
  select g true false true = S g /\ select g false true true = S g.
Proof. split; reflexivity. Qed.

(* Pointwise over the sealed sector. Fold the *other* exact bytes into
   [rest]; reconstruct uses the same XOR operand order, then checks the
   exact digest, before the ordinary typed frame verifier runs. *)
Definition encode_bit := xorb.
Definition restore_bit := xorb.
Theorem restore_erased_bit (data rest:bool) :
  restore_bit (encode_bit data rest) rest = data.
Proof. now destruct data, rest. Qed.

Definition available all one witness := orb all (andb one witness).
Theorem acknowledged_single_fault g p b all one witness :
  (p = true \/ b = true) ->
  (all = true \/ (one = true /\ witness = true)) ->
  select g p b (available all one witness) = S g.
Proof.
  intros H Hdata. apply exact_successor. split; [exact H|].
  unfold available. destruct Hdata as [->|[-> ->]].
  - reflexivity.
  - now destruct all.
Qed.

Local Open Scope string_scope.
Definition rust_offset_with {A:Type} (place:A->A->A) start ring := place start ring.
Definition rust_offset := rust_offset_with
 (fun start ring => "(" ++ start ++ " + 2 * (g.get() % " ++ ring ++ ")) * BLOCK") "START_BLOCK" "SLOTS".
Redirect "redo-offset" Eval vm_compute in rust_offset.
