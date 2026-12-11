(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The raw verifier and manifest use the same compact checksum over the
   exact encoded chunk, not over the decoded file data or raw trailer. *)
Section SameSlice.
  Context {Bytes : Type}.
  Variable checksum : Bytes -> nat.

  Definition separate (raw manifest : nat) (input : Bytes) :=
    (checksum input =? raw) && (checksum input =? manifest).

  Definition reuse (raw manifest : nat) (input : Bytes) :=
    (checksum input =? raw) && (raw =? manifest).

  Theorem repeated_checksum_equivalence raw manifest input :
    separate raw manifest input = reuse raw manifest input.
  Proof.
    unfold separate, reuse.
    destruct (checksum input =? raw) eqn:E; [|reflexivity].
    apply Nat.eqb_eq in E. now rewrite E.
  Qed.

  Theorem mismatched_manifest_refuses_verified_bytes raw manifest input :
    raw <> manifest -> reuse raw manifest input = false.
  Proof.
    intros H. unfold reuse. rewrite (proj2 (Nat.eqb_neq _ _) H).
    now rewrite andb_false_r.
  Qed.
End SameSlice.

Print Assumptions repeated_checksum_equivalence.
Print Assumptions mismatched_manifest_refuses_verified_bytes.
