(* SPDX-License-Identifier: Apache-2.0 OR MIT *)
From Stdlib Require Import Arith PeanoNat Lia List.
Import ListNotations.

(* One dataset owner. A witness is minted only after verifying the selected
   layout edge, the exact placement receipt, and the complete framed payload.
   Token equality abstracts the exact record fields and content digest; the
   digest determines bytes in this abstraction. This is not a hash proof. *)
Record witness := { token : nat; bytes : list nat }.
Definition agrees (edge : nat) (w : witness) := Nat.eqb edge (token w).

Definition select (warm : bool) (edge : nat) (old : option witness)
    (lower : option witness) : option (list nat) :=
  let direct := match lower with
    | Some w => if agrees edge w then Some (bytes w) else None
    | None => None end in
  match warm, old with
  | true, Some w => if agrees edge w then Some (bytes w) else direct
  | _, _ => direct
  end.

Theorem no_witness_from_cold_or_prepare : forall edge resident lower,
  select false edge resident lower = select false edge None lower.
Proof. reflexivity. Qed.

Theorem a_different_record_cannot_hit : forall edge resident lower,
  token resident <> edge ->
  select true edge (Some resident) lower = select false edge None lower.
Proof.
  intros edge resident lower H. unfold select, agrees.
  destruct (edge =? token resident) eqn:E; [apply Nat.eqb_eq in E; congruence|reflexivity].
Qed.

Theorem equal_verified_record_returns_equal_bytes :
  forall edge old fresh,
    (token old = token fresh -> bytes old = bytes fresh) ->
    token fresh = edge ->
    select true edge (Some old) (Some fresh) = select false edge None (Some fresh).
Proof.
  intros edge old fresh H Hfresh. unfold select, agrees.
  destruct (edge =? token old) eqn:E; [|reflexivity].
  apply Nat.eqb_eq in E. rewrite (H ltac:(congruence)).
  rewrite Hfresh, Nat.eqb_refl. reflexivity.
Qed.

Definition charge (budget amount : nat) : option nat :=
  if amount <=? budget then Some (budget - amount) else None.

Theorem shared_extent_still_consumes_graph_budget : forall budget amount left,
  charge budget amount = Some left -> amount + left = budget.
Proof.
  intros b n l H. unfold charge in H. destruct (n <=? b) eqn:E; [|discriminate].
  inversion H; subst. apply Nat.leb_le in E. lia.
Qed.
