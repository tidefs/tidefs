(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The caller has already sealed and read back the prepared witness. One
   owner retains the exact predecessor and receipt through the handoff. *)
Inductive phase := Prepared | NormalsWritten | Verified | Installed | Fenced.

Definition write_normals p exact first second :=
  match p with
  | Prepared => if exact && first && second then NormalsWritten else Fenced
  | _ => p
  end.

Definition verify p durable first second witness :=
  match p with
  | NormalsWritten => if durable && first && second && witness then Verified else Fenced
  | _ => p
  end.

Definition accept p (live parked : nat) :=
  match p with
  | Verified => if live =? parked then Installed else Fenced
  | _ => p
  end.

Theorem submitted_normals_do_not_install live parked :
  accept NormalsWritten live parked = NormalsWritten.
Proof. reflexivity. Qed.

Theorem accept_requires_both_writes_one_barrier_and_all_readbacks
    live parked exact wrote_first wrote_second durable first second witness :
  accept (verify (write_normals Prepared exact wrote_first wrote_second)
    durable first second witness) live parked = Installed ->
  live = parked /\ exact = true /\ wrote_first = true /\ wrote_second = true /\
  durable = true /\ first = true /\ second = true /\ witness = true.
Proof.
  destruct exact, wrote_first, wrote_second, durable, first, second, witness;
    cbn; try discriminate.
  destruct (live =? parked) eqn:E; [|discriminate].
  intros _. apply Nat.eqb_eq in E. subst parked. repeat split.
Qed.

Theorem failed_barrier_cannot_install_or_retry live parked a b c :
  let failed := accept (verify NormalsWritten false a b c) live parked in
  failed = Fenced /\ write_normals failed true true true = Fenced.
Proof. split; reflexivity. Qed.

Print Assumptions accept_requires_both_writes_one_barrier_and_all_readbacks.
Print Assumptions failed_barrier_cannot_install_or_retry.
