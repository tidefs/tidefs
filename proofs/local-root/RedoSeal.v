(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia String.
Import ListNotations.

(* A writer never starts a second candidate without confirming the first or
   recovering under exclusive custody. A valid descriptor is issued only
   after the graph has completed its persistence barrier. The rotation picks
   the newest valid descriptor; graph failure is never a fallback to an old one. *)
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

Definition select (g:nat) (p b closure:bool) :=
  if orb p b then (if closure then Some (S g) else None) else Some g.
Theorem exact_successor g p b closure : select g p b closure = Some (S g) <->
  (p = true \/ b = true) /\ closure = true.
Proof. unfold select; destruct p,b,closure; simpl; intuition (try discriminate; injection H as H; lia). Qed.
Theorem published_corruption_is_not_rollback g p b :
  (p = true \/ b = true) -> select g p b false = None.
Proof. destruct p,b; simpl; intuition discriminate. Qed.
Theorem confirmed_survives g : select g true true true = Some (S g).
Proof. reflexivity. Qed.
Theorem either_matching_seal_suffices g :
  select g true false true = Some (S g) /\ select g false true true = Some (S g).
Proof. split; reflexivity. Qed.

Local Open Scope string_scope.
Definition rust_offset_with {A:Type} (place:A->A->A) start ring := place start ring.
Definition rust_offset := rust_offset_with
 (fun start ring => "(" ++ start ++ " + g.get() % " ++ ring ++ ") * BLOCK") "3" "SLOTS".
Redirect "redo-offset" Eval vm_compute in rust_offset.
