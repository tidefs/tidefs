(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* Witness equality denotes unchanged current payload and receipt births,
   under the same eligible Pool owner. The I/O layer establishes exact
   readback. This model does not model filesystem codecs or media. *)
Section Publication.
Context {Edge Key Witness : Type}.
Variable subject : Edge -> Key.
Variable verified : Edge -> Witness -> Prop.
Variable live : Key -> option Witness.

Definition valid (rows : list (Edge * Witness)) :=
  forall edge witness, In (edge, witness) rows -> verified edge witness.
Definition usable (edge : Edge) (rows : list (Edge * Witness)) :=
  exists witness, In (edge, witness) rows /\ live (subject edge) = Some witness.

Theorem proved_staged_edges_preserve_validity old submitted :
  valid old -> valid submitted -> valid (submitted ++ old).
Proof. unfold valid. intros H S edge witness I. apply in_app_or in I. firstorder. Qed.

Theorem reused_entry_proves_only_the_current_exact_edge rows edge :
  valid rows -> usable edge rows ->
  exists witness, live (subject edge) = Some witness /\ verified edge witness.
Proof. unfold valid, usable. intros H [w [I C]]. exists w. auto. Qed.

Theorem missing_or_changed_birth_cannot_reuse edge witness :
  live (subject edge) <> Some witness -> ~ usable edge [(edge,witness)].
Proof. unfold usable. intros H [w [[I|I] C]]; [now inversion I; subst|contradiction]. Qed.
End Publication.

Print Assumptions proved_staged_edges_preserve_validity.
Print Assumptions reused_entry_proves_only_the_current_exact_edge.
Print Assumptions missing_or_changed_birth_cannot_reuse.
