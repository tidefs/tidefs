(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* Restore replaces the selected dataset's existing grant, but must keep
   the other selected grants. Total data capacity bounds every placement,
   irrespective of reclaimable objects, append credit, or write policy. *)
Definition admits_offline_restore (capacity other restored : nat) : bool :=
  (other + restored <=? capacity)%nat.

Theorem impossible_restore_never_opens_writer capacity other restored :
  capacity < other + restored ->
  admits_offline_restore capacity other restored = false.
Proof. apply Nat.leb_gt. Qed.

Theorem restore_may_replace_its_own_grant capacity other selected restored :
  other + selected <= capacity -> restored <= selected ->
  admits_offline_restore capacity other restored = true.
Proof. intros. apply Nat.leb_le. lia. Qed.

(* The earlier inspection can open a writer, but publication must use
   the access policy on the writer's selected catalog. *)
Definition permits_restore_selection (preflight selected_read_only : bool) :=
  if selected_read_only then false else preflight.

Theorem read_only_selected_filesystem_cannot_roll_back preflight :
  permits_restore_selection preflight true = false.
Proof. reflexivity. Qed.
