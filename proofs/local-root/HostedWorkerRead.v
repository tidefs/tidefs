(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The provider is trusted to seal only the bytes obtained by verifying the
   exact submitted pair. Custody and live file authority are separate inputs. *)
Definition accepts verified sealed exact_size terminal chunk current
    (requested returned : nat) :=
  verified && sealed && exact_size && terminal &&
  (requested =? returned) && chunk && current.

Theorem other_witness_cannot_reply requested returned :
  requested <> returned ->
  accepts true true true true true true requested returned = false.
Proof. intros H. unfold accepts. now rewrite (proj2 (Nat.eqb_neq _ _) H). Qed.

Theorem worker_success_cannot_replace_custody_or_owner witness :
  accepts true true true false true true witness witness = false /\
  accepts true true true true true false witness witness = false.
Proof. split; unfold accepts; now rewrite ?Nat.eqb_refl. Qed.

Theorem unsealed_result_cannot_reply exact_size terminal chunk current requested returned :
  accepts true false exact_size terminal chunk current requested returned = false.
Proof. reflexivity. Qed.

Print Assumptions other_witness_cannot_reply.
Print Assumptions worker_success_cannot_replace_custody_or_owner.
Print Assumptions unsealed_result_cannot_reply.
