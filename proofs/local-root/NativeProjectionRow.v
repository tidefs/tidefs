(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat.
Import ListNotations.

(* The immutable inventory is held under exclusive ownership during projection.
   A row identity fixes its birth, storage interval, length and wire checksum.
   The successful ancestry walk finished frame and reference verification for
   every visited non-data row, but it does not read candidate data bodies. *)
Section Projection.
Context {row digest : Type}.
Variables (verified : row -> digest -> Prop) (nominated : row -> digest -> Prop).
Variables (protected : row -> Prop) (charged : row -> Prop).

Definition eligible (r : row) (d : digest) :=
  nominated r d /\ ~ protected r /\ charged r /\ verified r d.

Inductive observed : row -> digest -> Prop :=
| walked : forall r d, verified r d -> observed r d.

Definition reuse (r : row) (d : digest) (versions : list row)
    (is_data : bool) :=
  versions = [r] /\ is_data = false /\ observed r d.

Theorem reuse_requires_exact_verified_row r d versions is_data :
  reuse r d versions is_data -> verified r d.
Proof. intros (_ & _ & H). now inversion H. Qed.

Theorem reuse_never_supplies_data_verification r d versions :
  ~ reuse r d versions true.
Proof. intros (_ & H & _). discriminate. Qed.

Theorem reuse_never_chooses_between_versions r s tail d is_data :
  ~ reuse r d (r :: s :: tail) is_data.
Proof. intros (H & _). discriminate. Qed.

Theorem reuse_preserves_retirement_conditions r d versions is_data :
  nominated r d -> ~ protected r -> charged r -> reuse r d versions is_data ->
  eligible r d.
Proof. intros N P C R. unfold eligible; split; [exact N|]. split; [exact P|]. split; [exact C|]. eapply reuse_requires_exact_verified_row; exact R. Qed.
End Projection.

Print Assumptions reuse_requires_exact_verified_row.
Print Assumptions reuse_never_supplies_data_verification.
Print Assumptions reuse_never_chooses_between_versions.
Print Assumptions reuse_preserves_retirement_conditions.
