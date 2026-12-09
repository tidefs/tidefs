(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.

Section SnapshotDescriptorRetirement.
Context {Key : Type}.
Variable was_selected_snapshot_descriptor : Key -> Prop.
Variable has_exact_unheld_pair : Key -> Prop.

(* The selected Pool root supplies descriptor keys. Filesystem descendants
   are not supplied as descriptor candidates. The Pool checks the pair. *)
Definition omit (protected : list Key) (key : Key) :=
  was_selected_snapshot_descriptor key /\ ~ In key protected /\ has_exact_unheld_pair key.

Theorem no_selected_descriptor_omitted protected key :
  In key protected -> ~ omit protected key.
Proof. unfold omit. intros Hsel [_ [Hnot _]]. contradiction. Qed.

Theorem no_filesystem_descendant_omitted_via_descriptor protected key :
  ~ was_selected_snapshot_descriptor key -> ~ omit protected key.
Proof. unfold omit. intros Hnot [Hcandidate _]. contradiction. Qed.

Theorem exact_removed_descriptor_eligible protected key :
  was_selected_snapshot_descriptor key -> ~ In key protected ->
  has_exact_unheld_pair key -> omit protected key.
Proof. unfold omit. auto. Qed.
End SnapshotDescriptorRetirement.
