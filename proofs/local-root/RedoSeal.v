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
Definition select (g:nat) (p b closure:bool) :=
  if orb p b then (if closure then Some (S g) else None) else Some g.
Theorem exact_successor g p b closure : select g p b closure = Some (S g) <->
  (p = true \/ b = true) /\ closure = true.
Proof.
  assert (H : Some g <> Some (S g)). { intros E. injection E as E. lia. }
  unfold select; destruct p,b,closure; simpl; intuition congruence.
Qed.
Theorem incomplete_refuses g p b :
  (p = true \/ b = true) -> select g p b false = None.
Proof. destruct p,b; simpl; intuition discriminate. Qed.
Theorem absent_seals_keep_prior g closure : select g false false closure = Some g.
Proof. reflexivity. Qed.
Theorem confirmed_survives g : select g true true true = Some (S g).
Proof. reflexivity. Qed.
Theorem either_matching_seal_suffices g :
  select g true false true = Some (S g) /\ select g false true true = Some (S g).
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
  select g p b (available all one witness) = Some (S g).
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
