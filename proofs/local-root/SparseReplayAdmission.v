From Stdlib Require Import List Arith.
Import ListNotations.

(* The publisher may materialize an overlaid chunk, convert an inline
   predecessor, or replace a stored chunk whose length changes. *)
Inductive Emits (patched inline resized : list nat) : nat -> Prop :=
| overlay : forall n, In n patched -> Emits patched inline resized n
| convert : forall n, In n inline -> Emits patched inline resized n
| resize : forall n, In n resized -> Emits patched inline resized n.

Definition candidate_keys (patched inline resized : list nat) := patched ++ inline ++ resized.

Theorem no_unchecked_emission : forall p i r n,
  Emits p i r n -> In n (candidate_keys p i r).
Proof. unfold candidate_keys. intros p i r n E. destruct E; repeat rewrite in_app_iff; auto. Qed.

Theorem probes_independent_of_logical_span : forall p i r,
  length (candidate_keys p i r) = length p + length i + length r.
Proof. unfold candidate_keys. intros; repeat rewrite length_app; now rewrite Nat.add_assoc. Qed.

Print Assumptions no_unchecked_emission.
Print Assumptions probes_independent_of_logical_span.
