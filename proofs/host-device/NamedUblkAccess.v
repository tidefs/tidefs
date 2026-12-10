(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool Lists.List.

(* The authority comes from the admitted catalog. The first override, in
   nearest-first order including the target, wins. Missing overrides are off. *)
Fixpoint read_only (lineage : list (option bool)) : bool :=
  match lineage with
  | nil => false
  | cons None ancestors => read_only ancestors
  | cons (Some mode) _ => mode
  end.

Definition device_ro (owner_ro : bool) (lineage : list (option bool)) : bool :=
  owner_ro || read_only lineage.
Definition accepts_mutation (owner_ro : bool) (lineage : list (option bool)) : bool :=
  negb (device_ro owner_ro lineage).

Lemma inherited_readonly_refuses_mutation : forall ancestors owner_ro,
  accepts_mutation owner_ro (None :: Some true :: ancestors) = false.
Proof. intros ? []; reflexivity. Qed.

Lemma local_off_overrides_parent : forall ancestors,
  accepts_mutation false (Some false :: ancestors) = true.
Proof. reflexivity. Qed.

(* The export pin persists through kernel publication and carrier shutdown.
   Catalog admission and pin creation are serialized by the one Pool owner. *)
Definition catalog_edit_allowed (pinned touches_ancestry : bool) : bool :=
  negb (pinned && touches_ancestry).
Lemma pinned_mode_cannot_change : catalog_edit_allowed true true = false.
Proof. reflexivity. Qed.

(* Exact orphan recovery retains the existing kernel mode. Capacity,
   incarnation and custody must also pass their independent checks. *)
Definition recover_mode (observed owner_ro : bool) (lineage : list (option bool)) :=
  Bool.eqb observed (device_ro owner_ro lineage).
Lemma admitted_recovery_agrees : forall observed owner_ro lineage,
  recover_mode observed owner_ro lineage = true -> observed = device_ro owner_ro lineage.
Proof. intros ? ? ? H; apply Bool.eqb_true_iff; exact H. Qed.
