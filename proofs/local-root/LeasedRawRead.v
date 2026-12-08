(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* The owner admits the physical record before releasing the lock. A lease
   rules out reuse while held; a valid disjoint append preserves the bytes
   at the admitted address. Publication and fd lifetime are separate. *)
Section Lease.
  Context {Address Bytes : Type}.
  Variable address : Address.
  Definition unchanged (a b : Address -> Bytes) := a address = b address.
  Inductive step : bool -> (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | append live a b : unchanged a b -> step live a b
  | reuse a b : step false a b.

  Inductive running : (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | idle a : running a a
  | run a b c : step true a b -> running b c -> running a c.

  Theorem admitted_address_preserved a b : running a b -> unchanged a b.
  Proof.
    induction 1 as [a|a b c move rest IH]; [reflexivity|].
    inversion move; subst. unfold unchanged in *. congruence.
  Qed.
End Lease.

From Stdlib Require Import Arith Lia.

(* The low bits track multiple live borrowers of the same generation.
   Releasing one cannot admit a checkpoint while another is still live. *)
Definition advance_generation generation borrowers :=
  if borrowers =? 0 then S generation else generation.

Theorem one_borrower_leaving_does_not_allow_reuse generation other :
  other > 0 -> advance_generation generation (S other - 1) = generation.
Proof.
  intros H. unfold advance_generation.
  destruct other; [lia | reflexivity].
Qed.
