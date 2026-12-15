(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

Definition payload := list nat.
Definition compare_bytes := list_eq_dec Nat.eq_dec.
Definition exact actual expected := if compare_bytes actual expected then true else false.

Record observation := Observe {
  root_birth : nat;
  verified : bool;
  same_location : bool;
  plain : bool;
  read_checksum_ok : bool;
  bytes : payload;
}.

Inductive result := Refused | Checked (exact : bool) | ReadFailed.

Definition compare_copy row expected :=
  if read_checksum_ok row then Checked (exact (map (fun x => x) (bytes row)) expected)
  else ReadFailed.

Definition compare_borrowed row receipt_birth expected :=
  if (S (root_birth row) =? receipt_birth) && verified row && same_location row && plain row
  then if read_checksum_ok row then Checked (exact (bytes row) expected) else ReadFailed
  else Refused.

Theorem admitted_preserves_checksum_and_exact_comparison row birth expected r :
  compare_borrowed row birth expected = r -> r <> Refused -> compare_copy row expected = r.
Proof.
  unfold compare_borrowed, compare_copy. now rewrite map_id;
    destruct (_ && _ && _ && _); intros H R; [exact H | contradiction R].
Qed.

Theorem accept_requires_bound_verified_bytes row birth expected :
  compare_borrowed row birth expected = Checked true ->
  birth = S (root_birth row) /\ verified row = true /\ same_location row = true /\
  plain row = true /\ read_checksum_ok row = true /\ bytes row = expected.
Proof.
  unfold compare_borrowed, exact.
  destruct (_ && _ && _ && _) eqn:G; try discriminate.
  destruct (read_checksum_ok row) eqn:C; try discriminate.
  destruct (compare_bytes (bytes row) expected); try discriminate.
  intros _. repeat rewrite andb_true_iff in G.
  destruct G as [[[B V] L] P]. apply Nat.eqb_eq in B. repeat split; congruence.
Qed.

Print Assumptions admitted_preserves_checksum_and_exact_comparison.
Print Assumptions accept_requires_bound_verified_bytes.
