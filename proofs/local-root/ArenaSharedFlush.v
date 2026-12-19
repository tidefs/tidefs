(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Authenticated adjacent generations on a single member. [None] includes a
   torn choice. All referenced closures in this model already verify. An
   unrelated authenticated branch remains out of scope. *)
Definition adjacent (x y : nat) := Nat.eqb (S x) y.
Definition compatible (x y : nat) := Nat.eqb x y || adjacent x y || adjacent y x.

Definition recover (a b witness : option nat) : option nat :=
  let normal :=
    match a, b with
    | Some x, Some y => if compatible x y then Some (Nat.max x y) else None
    | Some x, None | None, Some x => Some x
    | None, None => witness
    end in
  match normal, witness with
  | Some x, Some w => if compatible x w then Some x else None
  | _, _ => normal
  end.

Definition old_or_torn (g : nat) (slot : option nat) :=
  slot = Some g \/ slot = Some (S g) \/ slot = None.

(* During G+1's normal flush, grant the medium arbitrary persistence of
   these two writes and arbitrary persistence of inert G+2 data/pages.
   Those pages are not named by any of the three choices. *)
Theorem retaining_the_current_witness_preserves_the_cut g a b :
  old_or_torn g a -> old_or_torn g b ->
  recover a b (Some (S g)) = Some g \/ recover a b (Some (S g)) = Some (S g).
Proof.
  assert (next : compatible g (S g) = true).
  { unfold compatible, adjacent. now rewrite Nat.eqb_refl, Bool.orb_true_r. }
  assert (prev : compatible (S g) g = true).
  { unfold compatible, adjacent. now rewrite Nat.eqb_refl, Bool.orb_true_r. }
  assert (same : forall x, compatible x x = true).
  { intros x. unfold compatible. now rewrite Nat.eqb_refl. }
  intros [-> | [-> | ->]] [-> | [-> | ->]];
    unfold recover; rewrite ?next, ?prev, ?same, ?Nat.max_id;
    try (rewrite Nat.max_l by lia); try (rewrite Nat.max_r by lia);
    rewrite ?next, ?same; auto.
Qed.

(* Advancing the witness during the earlier normal flush can expose G+2
   alongside both intact G normals. This cut requires no torn copy. *)
Theorem publishing_the_future_witness_early_can_prevent_import g :
  recover (Some g) (Some g) (Some (S (S g))) = None.
Proof.
  assert (same : compatible g g = true).
  { unfold compatible. now rewrite Nat.eqb_refl. }
  assert (far : compatible g (S (S g)) = false).
  { unfold compatible, adjacent.
    assert (A : Nat.eqb g (S (S g)) = false) by (apply Nat.eqb_neq; lia).
    assert (B : Nat.eqb (S (S (S g))) g = false) by (apply Nat.eqb_neq; lia).
    assert (C : Nat.eqb (S g) (S (S g)) = false) by (apply Nat.eqb_neq; lia).
    now rewrite A, B, C. }
  unfold recover. now rewrite same, Nat.max_id, far.
Qed.

(* If the witness is skipped altogether, a surviving witness after reply
   still names the older acknowledged generation. *)
Theorem keeping_the_old_witness_at_reply_can_lose_the_acknowledged_cut g :
  recover None None (Some g) = Some g /\
  recover None None (Some g) <> Some (S g).
Proof.
  assert (same : compatible g g = true).
  { unfold compatible. now rewrite Nat.eqb_refl. }
  unfold recover. rewrite same. split; [reflexivity |].
  intros H. injection H. lia.
Qed.

Print Assumptions retaining_the_current_witness_preserves_the_cut.
Print Assumptions publishing_the_future_witness_early_can_prevent_import.
Print Assumptions keeping_the_old_witness_at_reply_can_lose_the_acknowledged_cut.
